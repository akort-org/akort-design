use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    ModuleKind, NodeId, NodeKind, NodeRecord, PageMeta, SharedStyle, SourceSpan, UseDecl,
    VariableCollection, VariableType, VariableValue, authored_ref, join_ref, split_ref,
    split_scoped_id,
};
use crate::linker::graph::{LoadedModule, ProjectGraph, is_synthetic_default_page};
use crate::linker::manifest::MANIFEST_FILE;
use crate::split_io::split_import::{SYMBOL_ONLY_PAGE_ALIAS_PREFIX, aliases_place_masters};

use super::refs::{
    resolve_color_token_ref, resolve_token_ref_parts, rewrite_effect_tokens, rewrite_guide_tokens,
    rewrite_paint_tokens, rewrite_text_style_tokens, try_find_component_in_module,
};

pub(super) fn merge_module_collections(
    module_path: &str,
    collections: &BTreeMap<String, VariableCollection>,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
    merged: &mut BTreeMap<String, VariableCollection>,
) -> DesignResult<()> {
    for (col_key, col) in collections {
        let mut resolved_col = col.clone();
        for (var_key, var_def) in &mut resolved_col.variables {
            for val in var_def.values_by_mode.values_mut() {
                if let VariableValue::Alias { collection, name } = val {
                    let (base, alpha) = split_ref(name)?;
                    if alpha.is_some() && var_def.var_type != VariableType::Color {
                        return Err(DesignError::Link(format!(
                            "token `{col_key}.{var_key}` in `{module_path}` is {:?}, but its alias `{}` has an alpha, which works only on a colour",
                            var_def.var_type,
                            authored_ref(name)
                        )));
                    }
                    let raw = if collection.starts_with('$') {
                        Some(format!("{collection}.{name}"))
                    } else if collection.is_empty() && !name.is_empty() {
                        Some(name.clone())
                    } else if !collection.is_empty() {
                        let mod_aliases = alias_tables.get(module_path);
                        let collection_is_alias =
                            mod_aliases.is_some_and(|m| m.contains_key(collection.as_str()));
                        let local_col = collections
                            .get(collection.as_str())
                            .or_else(|| collections.values().find(|c| c.name == *collection));
                        if collection_is_alias || local_col.is_none() {
                            Some(format!("{collection}.{name}"))
                        } else if let Some(col_def) = local_col
                            && (col_def.variables.contains_key(base)
                                || col_def.variables.values().any(|v| v.name == base))
                        {
                            None
                        } else if base.starts_with('$') || base.contains('.') {
                            Some(name.clone())
                        } else {
                            let full = format!("{collection}.{name}");
                            let shown = alpha.map_or_else(|| full.clone(), |_| authored_ref(&full));
                            return Err(DesignError::Link(format!(
                                "unresolved token alias `{shown}` in `{module_path}`"
                            )));
                        }
                    } else {
                        None
                    };
                    if let Some(raw_ref) = raw {
                        let found =
                            resolve_token_ref_parts(&raw_ref, module_path, graph, alias_tables)?;
                        *collection = found.collection;
                        *name = join_ref(&found.name, found.alpha);
                    }
                }
            }
        }

        match merged.entry(col_key.clone()) {
            Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                for mode in resolved_col.modes {
                    if !existing.modes.iter().any(|m| m.id == mode.id) {
                        existing.modes.push(mode);
                    }
                }
                for (var_key, mut var_def) in resolved_col.variables {
                    if let Some(prev) = existing.variables.get(&var_key) {
                        // `semantic` is metadata: it never conflicts, the later declaration wins,
                        // and a redefinition without one never clears it.
                        let semantic = var_def.semantic.or(prev.semantic);
                        var_def.semantic = prev.semantic;
                        if prev != &var_def {
                            return Err(DesignError::Link(format!(
                                "conflicting duplicate token `{col_key}.{var_key}` redefined in `{module_path}`"
                            )));
                        }
                        var_def.semantic = semantic;
                    }
                    existing.variables.insert(var_key, var_def);
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(resolved_col);
            }
        }
    }
    Ok(())
}

pub(super) fn merge_module_styles(
    module_path: &str,
    styles: &BTreeMap<String, SharedStyle>,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
    merged: &mut BTreeMap<String, SharedStyle>,
) -> DesignResult<()> {
    for (style_key, style) in styles {
        let mut resolved_style = style.clone();
        for paint in &mut resolved_style.paints {
            rewrite_paint_tokens(paint, module_path, graph, alias_tables)?;
        }
        rewrite_effect_tokens(
            &mut resolved_style.effects,
            module_path,
            graph,
            alias_tables,
        )?;
        rewrite_guide_tokens(&mut resolved_style.guides, module_path, graph, alias_tables)?;
        if let Some(ts) = &mut resolved_style.text_style {
            rewrite_text_style_tokens(ts, module_path, graph, alias_tables)?;
        }
        match merged.entry(style_key.clone()) {
            Entry::Occupied(entry) => {
                if entry.get() != &resolved_style {
                    return Err(DesignError::Link(format!(
                        "conflicting duplicate style `{style_key}` redefined in `{module_path}`"
                    )));
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(resolved_style);
            }
        }
    }
    Ok(())
}

pub(super) fn collect_primary_modules(graph: &ProjectGraph) -> Vec<String> {
    if graph.entrypoint == MANIFEST_FILE {
        return graph
            .topo_order
            .iter()
            .filter(|path| {
                graph.modules.get(*path).is_some_and(|m| {
                    matches!(
                        m.kind,
                        ModuleKind::Screen | ModuleKind::Page | ModuleKind::Component
                    )
                })
            })
            .cloned()
            .collect();
    }

    let mut included: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::from([graph.entrypoint.clone()]);
    while let Some(path) = queue.pop_front() {
        if !included.insert(path.clone()) {
            continue;
        }
        if let Some(module) = graph.modules.get(&path)
            && module.kind == ModuleKind::Page
        {
            for use_decl in &module.parsed.uses {
                if let Some(target) = graph.modules.get(&use_decl.module_path)
                    && matches!(
                        target.kind,
                        ModuleKind::Screen | ModuleKind::Page | ModuleKind::Component
                    )
                {
                    queue.push_back(use_decl.module_path.clone());
                }
            }
        }
    }

    graph
        .topo_order
        .iter()
        .filter(|path| included.contains(*path))
        .cloned()
        .collect()
}

pub(super) fn assemble_pages(
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
    primary_modules: &[String],
    packed_modules: &BTreeSet<String>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    node_to_file: &mut BTreeMap<NodeId, SourceSpan>,
) -> DesignResult<Vec<PageMeta>> {
    let mut collected_pages: Vec<(String, PageMeta)> = Vec::new();
    for rel_path in primary_modules {
        let Some(module) = graph.modules.get(rel_path) else {
            continue;
        };
        match module.kind {
            ModuleKind::Page => {
                for page in &module.parsed.document.pages {
                    collected_pages.push((rel_path.clone(), page.clone()));
                }
            }
            ModuleKind::SingleFile => {
                let has_explicit = module
                    .parsed
                    .document
                    .pages
                    .iter()
                    .any(|p| !is_synthetic_default_page(&module.parsed, p));
                for page in &module.parsed.document.pages {
                    if !has_explicit || !is_synthetic_default_page(&module.parsed, page) {
                        collected_pages.push((rel_path.clone(), page.clone()));
                    }
                }
            }
            ModuleKind::Screen | ModuleKind::Component => {
                for page in &module.parsed.document.pages {
                    if !is_synthetic_default_page(&module.parsed, page) {
                        collected_pages.push((rel_path.clone(), page.clone()));
                    }
                }
            }
            ModuleKind::Token | ModuleKind::Theme => {}
        }
    }

    for (rel_path, page) in &mut collected_pages {
        if let Some(token) = &mut page.background_token {
            let place = "the background of a page";
            *token = resolve_color_token_ref(token, place, rel_path, graph, alias_tables)?;
        }
    }

    if !graph.manifest.manifest.pages.is_empty() {
        let mut ordered: Vec<(String, PageMeta)> = Vec::with_capacity(collected_pages.len());
        let mut used = vec![false; collected_pages.len()];
        for manifest_entry in &graph.manifest.manifest.pages {
            for (idx, (rel_path, page)) in collected_pages.iter().enumerate() {
                if !used[idx]
                    && (rel_path == manifest_entry
                        || page.id.as_str() == manifest_entry.as_str()
                        || page.name == *manifest_entry)
                {
                    used[idx] = true;
                    ordered.push((rel_path.clone(), page.clone()));
                }
            }
        }
        for (idx, item) in collected_pages.into_iter().enumerate() {
            if !used[idx] {
                ordered.push(item);
            }
        }
        collected_pages = ordered;
    }

    let mut claimed: BTreeSet<NodeId> = BTreeSet::new();
    for (_, page) in &mut collected_pages {
        let mut page_seen: BTreeSet<NodeId> = BTreeSet::new();
        page.root_children.retain(|id| page_seen.insert(id.clone()));
        for id in &page.root_children {
            claimed.insert(id.clone());
        }
    }

    let manifest = &graph.manifest.manifest;
    let page_root_order = &manifest.page_root_order;
    if aliases_place_masters(manifest, graph.preservation.is_some()) {
        // A page with an instance of a master takes it only when no page without one does.
        for skips_instanced in [true, false] {
            for (rel_path, page) in &mut collected_pages {
                let Some(uses) = PageUses::of(rel_path, graph, packed_modules) else {
                    continue;
                };
                let instanced = if skips_instanced {
                    collect_page_instanced_component_modules(
                        rel_path,
                        uses.page_mod,
                        graph,
                        alias_tables,
                    )
                } else {
                    BTreeSet::new()
                };
                for (use_decl, target_mod) in uses.targets() {
                    if target_mod.kind == ModuleKind::Component
                        && (use_decl.alias.starts_with(SYMBOL_ONLY_PAGE_ALIAS_PREFIX)
                            || instanced.contains(&use_decl.module_path))
                    {
                        continue;
                    }
                    for root_id in collect_packed_module_roots(target_mod, nodes) {
                        if claimed.insert(root_id.clone()) {
                            page.root_children.push(root_id);
                        }
                    }
                }
            }
        }
    } else {
        for (rel_path, page) in &mut collected_pages {
            let Some(uses) = PageUses::of(rel_path, graph, packed_modules) else {
                continue;
            };
            let stated = StatedRoots::of_page(rel_path, page, page_root_order, nodes);
            let is_stated =
                |id: &NodeId| stated.as_ref().is_some_and(|list| list.rank(id).is_some());
            for (_, target_mod) in uses.targets() {
                for root_id in collect_packed_module_roots(target_mod, nodes) {
                    let lies_on_page = target_mod.kind == ModuleKind::Screen || is_stated(&root_id);
                    if lies_on_page && claimed.insert(root_id.clone()) {
                        page.root_children.push(root_id);
                    }
                }
            }
        }
    }

    for (rel_path, page) in &mut collected_pages {
        let stated = StatedRoots::of_page(rel_path, page, page_root_order, nodes);
        reorder_page_root_children(page, stated.as_ref(), nodes);
    }

    for (rel_path, page) in &collected_pages {
        let Some(module) = graph.modules.get(rel_path) else {
            continue;
        };
        if is_synthetic_default_page(&module.parsed, page) {
            continue;
        }
        let span = module
            .parsed
            .spans
            .get(&page.id)
            .map(|existing| {
                let mut cloned = existing.clone();
                if cloned.file.is_empty() {
                    cloned.file = rel_path.clone();
                }
                cloned
            })
            .unwrap_or_else(|| SourceSpan::file_only(rel_path.as_str()));
        node_to_file.insert(page.id.clone(), span);
    }

    let mut pages: Vec<PageMeta> = collected_pages.into_iter().map(|(_, p)| p).collect();
    let top_level_roots: Vec<NodeId> = nodes
        .values()
        .filter(|n| n.parent.is_none())
        .map(|n| n.id.clone())
        .collect();
    let non_component_roots: Vec<NodeId> = nodes
        .values()
        .filter(|n| {
            n.parent.is_none() && !matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet)
        })
        .map(|n| n.id.clone())
        .collect();
    if pages.is_empty() && !top_level_roots.is_empty() {
        let root_children = if non_component_roots.is_empty() {
            top_level_roots
        } else {
            non_component_roots
        };
        pages.push(PageMeta {
            id: NodeId::new("page.default"),
            name: graph.manifest.manifest.name.clone(),
            background: None,
            background_token: None,
            root_children,
        });
    } else if !pages.is_empty() {
        for root_id in non_component_roots {
            if claimed.insert(root_id.clone()) {
                pages[0].root_children.push(root_id);
            }
        }
    }

    Ok(pages)
}

fn is_parser_synthesized_order_key(key: &str) -> bool {
    key.len() == 6 && key.bytes().all(|b| b.is_ascii_digit())
}

/// The screens and components that a file in `pages/` imports.
struct PageUses<'a> {
    page_mod: &'a LoadedModule,
    graph: &'a ProjectGraph,
    packed_modules: &'a BTreeSet<String>,
}

impl<'a> PageUses<'a> {
    fn of(
        rel_path: &str,
        graph: &'a ProjectGraph,
        packed_modules: &'a BTreeSet<String>,
    ) -> Option<Self> {
        let page_mod = graph.modules.get(rel_path)?;
        (page_mod.kind == ModuleKind::Page).then_some(Self {
            page_mod,
            graph,
            packed_modules,
        })
    }

    fn targets(&self) -> impl Iterator<Item = (&'a UseDecl, &'a LoadedModule)> {
        let (graph, packed) = (self.graph, self.packed_modules);
        let uses = self.page_mod.parsed.uses.iter();
        uses.filter(|decl| packed.contains(&decl.module_path))
            .filter_map(|decl| Some((decl, graph.modules.get(&decl.module_path)?)))
            .filter(|(_, target)| matches!(target.kind, ModuleKind::Screen | ModuleKind::Component))
    }
}

/// The roots that `page_root_order` in the manifest lists for one page.
struct StatedRoots<'a> {
    ranks: BTreeMap<&'a str, usize>,
    nodes: &'a BTreeMap<NodeId, NodeRecord>,
}

impl<'a> StatedRoots<'a> {
    fn of_page(
        rel_path: &str,
        page: &PageMeta,
        page_root_order: &'a BTreeMap<String, Vec<String>>,
        nodes: &'a BTreeMap<NodeId, NodeRecord>,
    ) -> Option<Self> {
        let listed = page_root_order
            .get(rel_path)
            .or_else(|| page_root_order.get(page.id.as_str()))
            .or_else(|| page_root_order.get(&page.name))?;
        let mut ranks = BTreeMap::new();
        for (idx, entry) in listed.iter().enumerate() {
            ranks.entry(entry.as_str()).or_insert(idx);
        }
        Some(Self { ranks, nodes })
    }

    fn rank(&self, id: &NodeId) -> Option<usize> {
        if let Some(rank) = self.ranks.get(id.as_str()) {
            return Some(*rank);
        }
        if split_scoped_id(id.as_str()).is_some() {
            return None;
        }
        let source_id = self.nodes.get(id)?.source_id.as_ref()?;
        self.ranks.get(source_id.as_str()).copied()
    }
}

fn reorder_page_root_children(
    page: &mut PageMeta,
    stated: Option<&StatedRoots<'_>>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
) {
    if page.root_children.len() <= 1 {
        return;
    }

    if let Some(stated) = stated {
        let rank = |id: &NodeId| stated.rank(id).unwrap_or(usize::MAX);
        page.root_children.sort_by_cached_key(rank);
        return;
    }

    let all_have_persisted_order_keys = page.root_children.iter().all(|root_id| {
        nodes.get(root_id).is_some_and(|n| {
            !n.order_key.is_empty() && !is_parser_synthesized_order_key(&n.order_key)
        })
    });
    if all_have_persisted_order_keys {
        let mut indexed: Vec<(&str, usize, NodeId)> = page
            .root_children
            .drain(..)
            .enumerate()
            .map(|(orig_idx, id)| {
                let key = nodes.get(&id).map_or("", |n| n.order_key.as_str());
                (key, orig_idx, id)
            })
            .collect();
        indexed.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(&b.1)));
        page.root_children = indexed.into_iter().map(|(_, _, id)| id).collect();
    }
}

fn collect_page_instanced_component_modules(
    rel_path: &str,
    page_mod: &LoadedModule,
    graph: &ProjectGraph,
    alias_tables: &BTreeMap<String, BTreeMap<String, String>>,
) -> BTreeSet<String> {
    let mod_aliases = alias_tables.get(rel_path);
    let used_component_paths: Vec<&str> = page_mod
        .parsed
        .uses
        .iter()
        .filter_map(|u| {
            graph
                .modules
                .get(&u.module_path)
                .filter(|m| m.kind == ModuleKind::Component)
                .map(|_| u.module_path.as_str())
        })
        .collect();

    let mut instanced_targets: BTreeSet<String> = BTreeSet::new();
    for node in page_mod.parsed.document.nodes.values() {
        if node.kind != NodeKind::Instance {
            continue;
        }
        let Some(comp_id) = &node.component_id else {
            continue;
        };
        let raw = comp_id.as_str();
        if let Some((_, target_path)) = split_scoped_id(raw) {
            if used_component_paths.contains(&target_path.as_str()) {
                instanced_targets.insert(target_path);
            }
            continue;
        }
        if let Some((prefix, _)) = raw.split_once("::")
            && let Some(target_path) = mod_aliases.and_then(|m| m.get(prefix))
        {
            instanced_targets.insert(target_path.clone());
            continue;
        }
        if let Some((prefix, _)) = raw.split_once('.')
            && let Some(target_path) = mod_aliases.and_then(|m| m.get(prefix))
        {
            instanced_targets.insert(target_path.clone());
            continue;
        }
        for &target_path in &used_component_paths {
            if matches!(
                try_find_component_in_module(target_path, raw, graph),
                Ok(Some(_))
            ) {
                instanced_targets.insert(target_path.to_owned());
            }
        }
    }
    instanced_targets
}

fn collect_packed_module_roots(
    target_mod: &LoadedModule,
    nodes: &BTreeMap<NodeId, NodeRecord>,
) -> Vec<NodeId> {
    let slot_fill_nodes: BTreeSet<&NodeId> = target_mod
        .parsed
        .slot_fills
        .values()
        .flatten()
        .flat_map(|fill| fill.children.iter())
        .collect();
    let mut target_roots: Vec<(&str, NodeId)> = target_mod
        .parsed
        .document
        .nodes
        .values()
        .filter(|n| {
            n.parent.is_none()
                && !slot_fill_nodes.contains(&n.id)
                && nodes
                    .get(&n.id)
                    .is_some_and(|packed| packed.parent.is_none())
        })
        .map(|n| (n.order_key.as_str(), n.id.clone()))
        .collect();
    target_roots.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(&b.1)));
    target_roots.into_iter().map(|(_, id)| id).collect()
}
