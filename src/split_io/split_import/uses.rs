use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind, ParsedModule,
    UseDecl, is_file_reference,
};
use crate::split_io::{module_alias_from_path, node_uses_tokens_or_styles};

pub(crate) const SYMBOL_ONLY_PAGE_ALIAS_PREFIX: &str = "ref_";

pub(crate) fn qualify_token_ref(
    raw: &str,
    tok_alias: &str,
    known_aliases: &BTreeSet<String>,
    token_collections: &BTreeSet<String>,
) -> String {
    let clean = raw.strip_prefix('$').unwrap_or(raw);
    if clean.is_empty() {
        return String::new();
    }
    // No module holds a token that the file lacks.
    if is_file_reference(clean) {
        return clean.to_owned();
    }
    let starts_with_collection = |candidate: &str| {
        token_collections
            .iter()
            .any(|col| crate::linker::strip_collection_prefix(candidate, col.as_str()).is_some())
    };
    let already_aliased = known_aliases.iter().any(|alias| {
        clean
            .strip_prefix(alias.as_str())
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(|rest| !starts_with_collection(clean) || starts_with_collection(rest))
    });
    if already_aliased {
        return clean.to_owned();
    }
    format!("{tok_alias}.{clean}")
}

pub(crate) fn qualify_style_ref(
    raw: &str,
    tok_alias: &str,
    known_aliases: &BTreeSet<String>,
) -> String {
    let clean = raw.strip_prefix('@').unwrap_or(raw);
    if clean.is_empty() {
        return String::new();
    }
    if is_file_reference(clean) {
        return clean.to_owned();
    }
    if known_aliases
        .iter()
        .any(|alias| clean.starts_with(&format!("{alias}.")))
    {
        return clean.to_owned();
    }
    let prefix = format!("{tok_alias}.");
    if clean.starts_with(&prefix) {
        clean.to_owned()
    } else {
        format!("{prefix}{clean}")
    }
}

fn qualify_paint_tokens(
    paint: &mut Paint,
    tok_alias: &str,
    known_aliases: &BTreeSet<String>,
    token_collections: &BTreeSet<String>,
) {
    match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => {
            if let Some(tok) = token_ref {
                *tok = qualify_token_ref(tok, tok_alias, known_aliases, token_collections);
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &mut stop.token_ref {
                    *tok = qualify_token_ref(tok, tok_alias, known_aliases, token_collections);
                }
            }
        }
        PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

fn qualify_node_tokens_and_styles(
    node: &mut NodeRecord,
    tok_alias: &str,
    known_aliases: &BTreeSet<String>,
    token_collections: &BTreeSet<String>,
) {
    for val in node.variable_bindings.fields.values_mut() {
        *val = qualify_token_ref(val, tok_alias, known_aliases, token_collections);
    }
    for paint in &mut node.fills {
        qualify_paint_tokens(paint, tok_alias, known_aliases, token_collections);
    }
    for stroke in &mut node.strokes {
        qualify_paint_tokens(
            &mut stroke.paint,
            tok_alias,
            known_aliases,
            token_collections,
        );
    }
    if let Some(text) = &mut node.text {
        if let Some(tok) = &mut text.default_style.color_token {
            *tok = qualify_token_ref(tok, tok_alias, known_aliases, token_collections);
        }
        for run in &mut text.runs {
            if let Some(tok) = &mut run.style.color_token {
                *tok = qualify_token_ref(tok, tok_alias, known_aliases, token_collections);
            }
        }
    }
    for ov in &mut node.instance_overrides {
        if let OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) = &mut ov.value {
            for paint in paints {
                qualify_paint_tokens(paint, tok_alias, known_aliases, token_collections);
            }
        }
    }
    for style_val in node.style_refs.values_mut() {
        *style_val = qualify_style_ref(style_val, tok_alias, known_aliases);
    }
}

pub(crate) fn wire_module_uses(
    modules: &mut BTreeMap<String, ParsedModule>,
    node_to_module: &BTreeMap<NodeId, String>,
    source_to_module: &BTreeMap<String, String>,
    has_tokens: bool,
) {
    let component_name_to_module = build_component_name_index(modules);
    let token_collections: BTreeSet<String> = modules
        .get("tokens/tokens.akdesign")
        .map(|m| {
            m.document
                .collections
                .iter()
                .flat_map(|(k, c)| [k.clone(), c.name.clone()])
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let module_kinds: BTreeMap<String, ModuleKind> =
        modules.iter().map(|(p, m)| (p.clone(), m.kind)).collect();
    let module_keys: Vec<String> = modules.keys().cloned().collect();

    for rel_path in module_keys {
        let Some(module) = modules.get(&rel_path) else {
            continue;
        };
        if module.kind == ModuleKind::Token {
            continue;
        }

        let mut needed_paths: BTreeSet<String> = BTreeSet::new();
        let mut instance_targets: Vec<(NodeId, String, String)> = Vec::new();
        let mut swap_targets: Vec<(NodeId, usize, String, String)> = Vec::new();
        let mut owned_component_paths: BTreeSet<String> = BTreeSet::new();
        let mut symbol_only_component_paths: BTreeSet<String> = BTreeSet::new();

        if has_tokens
            && module
                .document
                .nodes
                .values()
                .any(node_uses_tokens_or_styles)
        {
            needed_paths.insert("tokens/tokens.akdesign".to_owned());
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
            for (ov_idx, ov) in node.instance_overrides.iter().enumerate() {
                if let OverrideValue::ComponentSwap(comp_id) = &ov.value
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
                    swap_targets.push((node_id.clone(), ov_idx, target_mod, resolved_sym));
                }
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
            for (inst_id, ov_idx, target_mod, resolved_sym) in swap_targets {
                if let Some(alias) = path_to_alias.get(&target_mod)
                    && let Some(node) = module_mut.document.nodes.get_mut(&inst_id)
                    && let Some(ov) = node.instance_overrides.get_mut(ov_idx)
                    && let OverrideValue::ComponentSwap(comp_id) = &mut ov.value
                {
                    *comp_id = NodeId::new(format!("{alias}.{resolved_sym}"));
                }
            }

            if let Some(tok_alias) = path_to_alias.get("tokens/tokens.akdesign") {
                let known_token_aliases: BTreeSet<String> = module_mut
                    .uses
                    .iter()
                    .filter(|u| u.module_path.starts_with("tokens/"))
                    .map(|u| u.alias.clone())
                    .collect();
                for node in module_mut.document.nodes.values_mut() {
                    qualify_node_tokens_and_styles(
                        node,
                        tok_alias,
                        &known_token_aliases,
                        &token_collections,
                    );
                }
            }
        }
    }
}

pub(crate) fn build_component_name_index(
    modules: &BTreeMap<String, ParsedModule>,
) -> BTreeMap<String, String> {
    let mut index = BTreeMap::new();
    for (rel_path, module) in modules {
        for node in module.document.nodes.values() {
            if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
                && !node.name.is_empty()
            {
                index
                    .entry(node.name.clone())
                    .or_insert_with(|| rel_path.clone());
            }
        }
    }
    index
}

pub(crate) fn resolve_component_target_module(
    comp_id: &NodeId,
    owner: &ParsedModule,
    node_to_module: &BTreeMap<NodeId, String>,
    source_to_module: &BTreeMap<String, String>,
    component_name_to_module: &BTreeMap<String, String>,
) -> Option<(String, String)> {
    if let Some(path) = node_to_module.get(comp_id) {
        return Some((path.clone(), comp_id.as_str().to_owned()));
    }
    if let Some(path) = source_to_module.get(comp_id.as_str()) {
        return Some((path.clone(), comp_id.as_str().to_owned()));
    }
    let qualified = comp_id
        .as_str()
        .split_once("::")
        .or_else(|| comp_id.as_str().split_once('.'));
    if let Some((alias, sym)) = qualified
        && !sym.is_empty()
        && let Some(existing) = owner.uses.iter().find(|u| u.alias == alias)
    {
        return Some((existing.module_path.clone(), sym.to_owned()));
    }
    component_name_to_module
        .get(comp_id.as_str())
        .map(|path| (path.clone(), comp_id.as_str().to_owned()))
}

pub(crate) fn page_uses_need_alias_update(
    uses: &[UseDecl],
    owned_component_paths: &BTreeSet<String>,
    symbol_only_component_paths: &BTreeSet<String>,
) -> bool {
    uses.iter().any(|u| {
        (owned_component_paths.contains(&u.module_path)
            && u.alias.starts_with(SYMBOL_ONLY_PAGE_ALIAS_PREFIX))
            || (symbol_only_component_paths.contains(&u.module_path)
                && !u.alias.starts_with(SYMBOL_ONLY_PAGE_ALIAS_PREFIX))
    })
}

pub(crate) fn merge_page_uses_preserving_ownership(
    uses: &mut Vec<UseDecl>,
    needed_paths: &BTreeSet<String>,
    owned_component_paths: &BTreeSet<String>,
    symbol_only_component_paths: &BTreeSet<String>,
) {
    let mut by_path: BTreeMap<String, UseDecl> = BTreeMap::new();
    let mut used_aliases: BTreeSet<String> = BTreeSet::new();
    let mut flipped_old_aliases: BTreeMap<String, String> = BTreeMap::new();

    for decl in uses.drain(..) {
        let is_owned_comp = owned_component_paths.contains(&decl.module_path);
        let is_symbol_comp = symbol_only_component_paths.contains(&decl.module_path);
        let alias_mismatch = (is_owned_comp
            && decl.alias.starts_with(SYMBOL_ONLY_PAGE_ALIAS_PREFIX))
            || (is_symbol_comp && !decl.alias.starts_with(SYMBOL_ONLY_PAGE_ALIAS_PREFIX));
        if alias_mismatch {
            flipped_old_aliases.insert(decl.module_path, decl.alias);
            continue;
        }
        used_aliases.insert(decl.alias.clone());
        by_path.entry(decl.module_path.clone()).or_insert(decl);
    }

    for path in needed_paths {
        if by_path.contains_key(path) {
            continue;
        }
        let base_alias = if symbol_only_component_paths.contains(path) {
            format!(
                "{SYMBOL_ONLY_PAGE_ALIAS_PREFIX}{}",
                module_alias_from_path(path)
            )
        } else if owned_component_paths.contains(path) {
            flipped_old_aliases
                .get(path)
                .map(|old| {
                    let mut stripped = old.as_str();
                    while let Some(rest) = stripped.strip_prefix(SYMBOL_ONLY_PAGE_ALIAS_PREFIX) {
                        stripped = rest;
                    }
                    stripped
                })
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| module_alias_from_path(path))
        } else if path == "tokens/tokens.akdesign" {
            "tokens".to_owned()
        } else {
            module_alias_from_path(path)
        };
        let alias = disambiguate_alias(&base_alias, &mut used_aliases);
        by_path.insert(
            path.clone(),
            UseDecl {
                module_path: path.clone(),
                alias,
                span: None,
            },
        );
    }

    *uses = by_path.into_values().collect();
}

pub(crate) fn merge_uses_preserving_aliases(
    uses: &mut Vec<UseDecl>,
    needed_paths: &BTreeSet<String>,
) {
    let mut by_path: BTreeMap<String, UseDecl> = BTreeMap::new();
    let mut used_aliases: BTreeSet<String> = BTreeSet::new();
    for decl in uses.drain(..) {
        used_aliases.insert(decl.alias.clone());
        by_path.entry(decl.module_path.clone()).or_insert(decl);
    }

    for path in needed_paths {
        if by_path.contains_key(path) {
            continue;
        }
        let base_alias = if path == "tokens/tokens.akdesign" {
            "tokens".to_owned()
        } else {
            module_alias_from_path(path)
        };
        let alias = disambiguate_alias(&base_alias, &mut used_aliases);
        by_path.insert(
            path.clone(),
            UseDecl {
                module_path: path.clone(),
                alias,
                span: None,
            },
        );
    }

    *uses = by_path.into_values().collect();
}

pub(crate) fn disambiguate_alias(base: &str, used_aliases: &mut BTreeSet<String>) -> String {
    if used_aliases.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut suffix = 2_u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if used_aliases.insert(candidate.clone()) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}
