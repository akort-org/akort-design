use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind, ParsedModule,
    VariableValue,
};
use crate::split_io::split_import::{
    build_component_name_index, merge_page_uses_preserving_ownership,
    merge_uses_preserving_aliases, page_uses_need_alias_update, resolve_component_target_module,
};

use super::route::{
    TokenModuleIndex, collect_node_token_and_style_modules, collect_paint_token_modules,
    resolve_style_ref_target, resolve_token_ref_target,
};

fn rewrite_token_ref_with_alias(
    raw: &mut String,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    path_to_alias: &BTreeMap<String, String>,
) {
    let (canonical, def_mod) = resolve_token_ref_target(raw, existing_alias_to_path, token_index);
    if canonical.is_empty() {
        return;
    }
    if let Some(mod_path) = def_mod
        && let Some(alias) = path_to_alias.get(&mod_path)
    {
        *raw = format!("{alias}.{canonical}");
    }
}

fn rewrite_style_ref_with_alias(
    raw: &mut String,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    path_to_alias: &BTreeMap<String, String>,
) {
    let (canonical, def_mod) = resolve_style_ref_target(raw, existing_alias_to_path, token_index);
    if canonical.is_empty() {
        return;
    }
    if let Some(mod_path) = def_mod
        && let Some(alias) = path_to_alias.get(&mod_path)
    {
        *raw = format!("{alias}.{canonical}");
    }
}

fn rewrite_paint_tokens_per_module(
    paint: &mut Paint,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    path_to_alias: &BTreeMap<String, String>,
) {
    match &mut paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => {
            rewrite_token_ref_with_alias(tok, existing_alias_to_path, token_index, path_to_alias);
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &mut stop.token_ref {
                    rewrite_token_ref_with_alias(
                        tok,
                        existing_alias_to_path,
                        token_index,
                        path_to_alias,
                    );
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

fn rewrite_node_tokens_and_styles_per_module(
    node: &mut NodeRecord,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    path_to_alias: &BTreeMap<String, String>,
) {
    for val in node.variable_bindings.fields.values_mut() {
        rewrite_token_ref_with_alias(val, existing_alias_to_path, token_index, path_to_alias);
    }
    for paint in &mut node.fills {
        rewrite_paint_tokens_per_module(paint, existing_alias_to_path, token_index, path_to_alias);
    }
    for stroke in &mut node.strokes {
        rewrite_paint_tokens_per_module(
            &mut stroke.paint,
            existing_alias_to_path,
            token_index,
            path_to_alias,
        );
    }
    if let Some(text) = &mut node.text {
        if let Some(tok) = &mut text.default_style.color_token {
            rewrite_token_ref_with_alias(tok, existing_alias_to_path, token_index, path_to_alias);
        }
        for run in &mut text.runs {
            if let Some(tok) = &mut run.style.color_token {
                rewrite_token_ref_with_alias(
                    tok,
                    existing_alias_to_path,
                    token_index,
                    path_to_alias,
                );
            }
        }
    }
    for ov in &mut node.instance_overrides {
        if let OverrideValue::Fills(paints) = &mut ov.value {
            for paint in paints {
                rewrite_paint_tokens_per_module(
                    paint,
                    existing_alias_to_path,
                    token_index,
                    path_to_alias,
                );
            }
        }
    }
    for style_val in node.style_refs.values_mut() {
        rewrite_style_ref_with_alias(
            style_val,
            existing_alias_to_path,
            token_index,
            path_to_alias,
        );
    }
}

fn extract_external_token_alias_candidate(
    collection: &str,
    name: &str,
    local_collections: &BTreeMap<String, BTreeSet<String>>,
    existing_alias_to_path: &BTreeMap<String, String>,
) -> Option<String> {
    if collection.starts_with('$') {
        Some(format!("{collection}.{name}"))
    } else if collection.is_empty() && !name.is_empty() {
        Some(name.to_owned())
    } else if !collection.is_empty() {
        let collection_is_alias = existing_alias_to_path.contains_key(collection);
        let local_vars = local_collections.get(collection);
        if collection_is_alias || local_vars.is_none() {
            Some(format!("{collection}.{name}"))
        } else if local_vars.is_some_and(|vars| vars.contains(name)) {
            None
        } else if name.starts_with('$') || name.contains('.') {
            Some(name.to_owned())
        } else {
            None
        }
    } else {
        None
    }
}

pub(super) fn wire_sync_uses(
    modules: &mut BTreeMap<String, ParsedModule>,
    node_to_module: &BTreeMap<NodeId, String>,
    source_to_module: &BTreeMap<String, String>,
) {
    let component_name_to_module = build_component_name_index(modules);
    let token_index = TokenModuleIndex::from_modules(modules);
    let module_kinds: BTreeMap<String, ModuleKind> =
        modules.iter().map(|(p, m)| (p.clone(), m.kind)).collect();
    let module_keys: Vec<String> = modules.keys().cloned().collect();
    for rel_path in module_keys {
        let Some(module) = modules.get(&rel_path) else {
            continue;
        };
        if module.kind == ModuleKind::Theme {
            continue;
        }
        let existing_alias_to_path: BTreeMap<String, String> = module
            .uses
            .iter()
            .map(|u| (u.alias.clone(), u.module_path.clone()))
            .collect();

        if module.kind == ModuleKind::Token {
            let mut local_collections: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (col_key, col) in &module.document.collections {
                let mut vars = BTreeSet::new();
                for (var_key, var_def) in &col.variables {
                    vars.insert(var_key.clone());
                    if !var_def.name.is_empty() {
                        vars.insert(var_def.name.clone());
                    }
                }
                local_collections
                    .entry(col_key.clone())
                    .or_default()
                    .extend(vars.iter().cloned());
                if !col.name.is_empty() && col.name != *col_key {
                    local_collections
                        .entry(col.name.clone())
                        .or_default()
                        .extend(vars);
                }
            }

            let mut needed_paths: BTreeSet<String> = BTreeSet::new();
            for decl in &module.uses {
                if decl.module_path != rel_path
                    && module_kinds.get(&decl.module_path) == Some(&ModuleKind::Token)
                {
                    needed_paths.insert(decl.module_path.clone());
                }
            }
            for col in module.document.collections.values() {
                for var_def in col.variables.values() {
                    for val in var_def.values_by_mode.values() {
                        if let VariableValue::Alias { collection, name } = val
                            && let Some(candidate) = extract_external_token_alias_candidate(
                                collection,
                                name,
                                &local_collections,
                                &existing_alias_to_path,
                            )
                            && let (_, Some(def_mod)) = resolve_token_ref_target(
                                &candidate,
                                &existing_alias_to_path,
                                &token_index,
                            )
                            && def_mod != rel_path
                            && module_kinds.get(&def_mod) == Some(&ModuleKind::Token)
                        {
                            needed_paths.insert(def_mod);
                        }
                    }
                }
            }
            for style in module.document.styles.values() {
                for paint in &style.paints {
                    collect_paint_token_modules(
                        paint,
                        &existing_alias_to_path,
                        &token_index,
                        &rel_path,
                        &mut needed_paths,
                    );
                }
                if let Some(ts) = &style.text_style
                    && let Some(tok) = &ts.color_token
                    && let (_, Some(def_mod)) =
                        resolve_token_ref_target(tok, &existing_alias_to_path, &token_index)
                    && def_mod != rel_path
                {
                    needed_paths.insert(def_mod);
                }
            }
            needed_paths
                .retain(|p| p != &rel_path && module_kinds.get(p) == Some(&ModuleKind::Token));

            if let Some(module_mut) = modules.get_mut(&rel_path) {
                let had_stale = module_mut
                    .uses
                    .iter()
                    .any(|u| !needed_paths.contains(&u.module_path));
                let has_missing_use = needed_paths
                    .iter()
                    .any(|path| !module_mut.uses.iter().any(|u| &u.module_path == path));
                if had_stale {
                    module_mut
                        .uses
                        .retain(|u| needed_paths.contains(&u.module_path));
                }
                if has_missing_use {
                    merge_uses_preserving_aliases(&mut module_mut.uses, &needed_paths);
                }

                let path_to_alias: BTreeMap<String, String> = module_mut
                    .uses
                    .iter()
                    .map(|u| (u.module_path.clone(), u.alias.clone()))
                    .collect();

                for col in module_mut.document.collections.values_mut() {
                    for var_def in col.variables.values_mut() {
                        for val in var_def.values_by_mode.values_mut() {
                            if let VariableValue::Alias { collection, name } = val
                                && let Some(candidate) = extract_external_token_alias_candidate(
                                    collection,
                                    name,
                                    &local_collections,
                                    &existing_alias_to_path,
                                )
                            {
                                let (canonical, def_mod) = resolve_token_ref_target(
                                    &candidate,
                                    &existing_alias_to_path,
                                    &token_index,
                                );
                                if !canonical.is_empty()
                                    && let Some(mod_path) = def_mod
                                    && mod_path != rel_path
                                    && let Some(alias) = path_to_alias.get(&mod_path)
                                {
                                    if let Some((target_col, target_var)) =
                                        canonical.split_once('.')
                                    {
                                        *collection = format!("{alias}.{target_col}");
                                        *name = target_var.to_owned();
                                    } else {
                                        *collection = alias.clone();
                                        *name = canonical;
                                    }
                                }
                            }
                        }
                    }
                }

                for style in module_mut.document.styles.values_mut() {
                    for paint in &mut style.paints {
                        rewrite_paint_tokens_per_module(
                            paint,
                            &existing_alias_to_path,
                            &token_index,
                            &path_to_alias,
                        );
                    }
                    if let Some(ts) = &mut style.text_style
                        && let Some(tok) = &mut ts.color_token
                    {
                        rewrite_token_ref_with_alias(
                            tok,
                            &existing_alias_to_path,
                            &token_index,
                            &path_to_alias,
                        );
                    }
                }
            }
            continue;
        }

        let mut needed_paths: BTreeSet<String> = BTreeSet::new();
        let mut instance_targets: Vec<(NodeId, String, String)> = Vec::new();
        let mut owned_component_paths: BTreeSet<String> = BTreeSet::new();
        let mut symbol_only_component_paths: BTreeSet<String> = BTreeSet::new();

        if module.kind == ModuleKind::Page {
            for decl in &module.uses {
                if decl.module_path != rel_path
                    && module_kinds.get(&decl.module_path) == Some(&ModuleKind::Page)
                {
                    needed_paths.insert(decl.module_path.clone());
                }
            }
        }

        for page in &module.document.pages {
            for root_id in &page.root_children {
                if let Some(target_mod) = node_to_module.get(root_id)
                    && target_mod != &rel_path
                {
                    needed_paths.insert(target_mod.clone());
                    if module.kind == ModuleKind::Page
                        && module_kinds.get(target_mod) == Some(&ModuleKind::Component)
                    {
                        owned_component_paths.insert(target_mod.clone());
                    }
                }
            }
        }

        for (node_id, node) in &module.document.nodes {
            collect_node_token_and_style_modules(
                node,
                &existing_alias_to_path,
                &token_index,
                &rel_path,
                &mut needed_paths,
            );
            if node.kind == NodeKind::Instance
                && let Some(comp_id) = &node.component_id
                && let Some((target_mod, resolved_sym)) = resolve_component_target_module(
                    comp_id,
                    module,
                    node_to_module,
                    source_to_module,
                    &component_name_to_module,
                )
                && target_mod != rel_path
            {
                needed_paths.insert(target_mod.clone());
                if module.kind == ModuleKind::Page
                    && module_kinds.get(&target_mod) == Some(&ModuleKind::Component)
                    && !owned_component_paths.contains(&target_mod)
                {
                    symbol_only_component_paths.insert(target_mod.clone());
                }
                instance_targets.push((node_id.clone(), target_mod, resolved_sym));
            }
            for child_id in &node.children {
                if let Some(target_mod) = node_to_module.get(child_id)
                    && target_mod != &rel_path
                {
                    needed_paths.insert(target_mod.clone());
                }
            }
        }

        if let Some(module_mut) = modules.get_mut(&rel_path) {
            let had_stale = module_mut
                .uses
                .iter()
                .any(|u| !needed_paths.contains(&u.module_path));
            let has_missing_use = needed_paths
                .iter()
                .any(|path| !module_mut.uses.iter().any(|u| &u.module_path == path));
            let has_page_alias_mismatch = module_mut.kind == ModuleKind::Page
                && page_uses_need_alias_update(
                    &module_mut.uses,
                    &owned_component_paths,
                    &symbol_only_component_paths,
                );
            if had_stale {
                module_mut
                    .uses
                    .retain(|u| needed_paths.contains(&u.module_path));
            }
            if has_missing_use || has_page_alias_mismatch {
                if module_mut.kind == ModuleKind::Page {
                    merge_page_uses_preserving_ownership(
                        &mut module_mut.uses,
                        &needed_paths,
                        &owned_component_paths,
                        &symbol_only_component_paths,
                    );
                } else {
                    merge_uses_preserving_aliases(&mut module_mut.uses, &needed_paths);
                }
            }

            let path_to_alias: BTreeMap<String, String> = module_mut
                .uses
                .iter()
                .map(|u| (u.module_path.clone(), u.alias.clone()))
                .collect();

            for (inst_id, target_mod, resolved_sym) in instance_targets {
                if let Some(alias) = path_to_alias.get(&target_mod)
                    && let Some(node) = module_mut.document.nodes.get_mut(&inst_id)
                    && let Some(comp_id) = &mut node.component_id
                {
                    *comp_id = NodeId::new(format!("{alias}.{resolved_sym}"));
                }
            }

            for node in module_mut.document.nodes.values_mut() {
                rewrite_node_tokens_and_styles_per_module(
                    node,
                    &existing_alias_to_path,
                    &token_index,
                    &path_to_alias,
                );
            }
        }
    }
}
