use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ModuleKind, NodeId, NodeKind, NodeRecord, ParsedModule, ProjectManifest,
    SourceId, VariableValue, local_id, split_address, split_scoped_id,
};
use crate::linker::{classify_module_path, validate_folder_dag_edge, validate_rel_module_path};
use crate::source_path::is_source_path;
use crate::split_io::token_refs::{node_token_refs, page_token_refs, style_token_refs};
use crate::vcs::token_refs::{ref_base, shown_alias};

use super::plan::{validate_style_ref_in_modules, validate_token_ref_in_modules};
use super::route::ProjectIndex;

pub(super) fn validate_manifest_and_edited_pages(
    edited_doc: &AkDesignDocument,
    manifest: &ProjectManifest,
    modules: &BTreeMap<String, ParsedModule>,
) -> DesignResult<()> {
    let mut seen_manifest_page_modules: BTreeSet<&str> = BTreeSet::new();
    for entry in &manifest.pages {
        if entry.trim().is_empty() {
            return Err(DesignError::Validation(
                "empty page entry in project manifest".to_owned(),
            ));
        }
        if entry.contains('/') || is_source_path(entry) {
            validate_rel_module_path(entry)
                .map_err(|err| DesignError::Validation(err.to_string()))?;
        }
        let matched_rel_path: Option<&str> =
            if let Some((path, module)) = modules.get_key_value(entry) {
                if module.kind != ModuleKind::Page {
                    return Err(DesignError::Validation(format!(
                        "manifest page entry `{entry}` has kind {:?}, expected Page",
                        module.kind
                    )));
                }
                Some(path.as_str())
            } else {
                modules
                    .iter()
                    .find(|(_, m)| {
                        m.kind == ModuleKind::Page
                            && m.document
                                .pages
                                .iter()
                                .any(|p| p.id.as_str() == entry.as_str() || p.name == *entry)
                    })
                    .map(|(path, _)| path.as_str())
            };
        let Some(rel_path) = matched_rel_path else {
            return Err(DesignError::Validation(format!(
                "manifest page entry `{entry}` does not match any page module in split project"
            )));
        };
        if !seen_manifest_page_modules.insert(rel_path) {
            return Err(DesignError::Validation(format!(
                "duplicate page entry `{entry}` resolving to `{rel_path}` in project manifest"
            )));
        }
    }

    let mut seen_page_ids: BTreeSet<&NodeId> = BTreeSet::new();
    let mut seen_root_children: BTreeSet<&NodeId> = BTreeSet::new();
    for page in &edited_doc.pages {
        if !seen_page_ids.insert(&page.id) {
            return Err(DesignError::Validation(format!(
                "duplicate page id `{}` in edited document",
                page.id
            )));
        }
        for root_id in &page.root_children {
            if !seen_root_children.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "duplicate or shared page root_children entry `{root_id}` in page `{}`",
                    page.id
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn lookup_existing_module<'a>(
    node_id: &NodeId,
    node: &NodeRecord,
    edited_doc: &AkDesignDocument,
    index: &'a ProjectIndex,
) -> Option<&'a String> {
    if let Some(path) = index.node_id_to_module.get(node_id) {
        return Some(path);
    }
    if let Some((local, rel_path)) = split_scoped_id(node_id.as_str())
        && let Some(path) = index
            .file_local_to_module
            .get(&(rel_path, local.into_owned()))
    {
        return Some(path);
    }
    if let Some(file) = edited_doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(node_id))
        .map(|span| span.file.as_str())
        .filter(|file| !file.is_empty())
    {
        if let Some(path) = index
            .file_local_to_module
            .get(&(file.to_owned(), local_id(node_id).into_owned()))
        {
            return Some(path);
        }
        if let Some(sid) = &node.source_id
            && let Some(path) = index
                .file_local_to_module
                .get(&(file.to_owned(), sid.as_str().to_owned()))
        {
            return Some(path);
        }
    }
    node.source_id
        .as_ref()
        .and_then(|sid| index.unique_source_id_to_module.get(sid))
        .or_else(|| {
            node.wire_guid
                .and_then(|wg| index.wire_guid_to_module.get(&wg))
        })
        .or_else(|| {
            edited_doc
                .preserved
                .as_deref()
                .and_then(|p| p.source_to_wire.get(node_id))
                .and_then(|wg| index.wire_guid_to_module.get(wg))
        })
}

pub fn validate_merged_modules(modules: &BTreeMap<String, ParsedModule>) -> DesignResult<()> {
    validate_merged_modules_inner(modules, false)
}

pub(super) fn validate_merged_modules_pre_localize(
    modules: &BTreeMap<String, ParsedModule>,
) -> DesignResult<()> {
    validate_merged_modules_inner(modules, true)
}

pub(super) fn validate_per_module_source_ids(
    modules: &BTreeMap<String, ParsedModule>,
) -> DesignResult<()> {
    for (rel_path, module) in modules {
        let mut seen_in_file: BTreeMap<&SourceId, &NodeId> = BTreeMap::new();
        for (node_id, node) in &module.document.nodes {
            if let Some(sid) = &node.source_id
                && let Some(prev_id) = seen_in_file.insert(sid, node_id)
            {
                return Err(DesignError::Validation(format!(
                    "duplicate SourceId `{sid}` in `{rel_path}` (`{prev_id}` and `{node_id}`)"
                )));
            }
        }
    }
    Ok(())
}

fn validate_merged_modules_inner(
    modules: &BTreeMap<String, ParsedModule>,
    allow_scoped_source_id_overlap: bool,
) -> DesignResult<()> {
    let mut all_nodes: BTreeMap<&NodeId, (&str, &NodeRecord)> = BTreeMap::new();
    let mut all_page_ids: BTreeMap<&NodeId, &str> = BTreeMap::new();

    for (rel_path, module) in modules {
        match module.kind {
            ModuleKind::Token => {
                if !module.document.nodes.is_empty() || !module.document.pages.is_empty() {
                    return Err(DesignError::Validation(format!(
                        "token module `{rel_path}` must not contain nodes or pages"
                    )));
                }
            }
            ModuleKind::Component => {
                for node in module.document.nodes.values() {
                    if node.is_artboard {
                        return Err(DesignError::Validation(format!(
                            "component module `{rel_path}` must not contain artboard `{}`",
                            node.id
                        )));
                    }
                }
            }
            ModuleKind::Screen => {
                if !module.document.collections.is_empty() || !module.document.styles.is_empty() {
                    return Err(DesignError::Validation(format!(
                        "screen module `{rel_path}` must not contain token collections or styles"
                    )));
                }
                for node in module.document.nodes.values() {
                    if node.parent.is_none()
                        && matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
                    {
                        return Err(DesignError::Validation(format!(
                            "screen module `{rel_path}` must not contain top-level component `{}`",
                            node.id
                        )));
                    }
                }
            }
            ModuleKind::Theme | ModuleKind::Page | ModuleKind::SingleFile => {}
        }

        for use_decl in &module.uses {
            let target_kind = if let Some(target_mod) = modules.get(&use_decl.module_path) {
                Some(target_mod.kind)
            } else if module.kind != ModuleKind::SingleFile {
                classify_module_path(&use_decl.module_path, false).ok()
            } else {
                None
            };
            if let Some(to_kind) = target_kind {
                validate_folder_dag_edge(module.kind, to_kind, rel_path, &use_decl.module_path)
                    .map_err(|err| DesignError::Validation(err.to_string()))?;
            }
        }

        for page in &module.document.pages {
            if let Some(prev_mod) = all_page_ids.insert(&page.id, rel_path.as_str()) {
                return Err(DesignError::Validation(format!(
                    "duplicate page id `{}` across `{prev_mod}` and `{rel_path}`",
                    page.id
                )));
            }
        }
        let mut seen_source_ids_in_file: BTreeMap<&SourceId, &NodeId> = BTreeMap::new();
        for (node_id, node) in &module.document.nodes {
            if &node.id != node_id {
                return Err(DesignError::Validation(format!(
                    "node map key `{node_id}` does not match NodeRecord.id `{}` in `{rel_path}`",
                    node.id
                )));
            }
            if let Some((prev_mod, _)) = all_nodes.insert(node_id, (rel_path.as_str(), node)) {
                return Err(DesignError::Validation(format!(
                    "duplicate NodeId `{node_id}` across `{prev_mod}` and `{rel_path}`"
                )));
            }
            if let Some(sid) = &node.source_id
                && let Some(prev_id) = seen_source_ids_in_file.insert(sid, node_id)
            {
                let will_disambiguate = allow_scoped_source_id_overlap
                    && (split_scoped_id(node_id.as_str())
                        .is_some_and(|(local, _)| local.as_ref() == sid.as_str())
                        || split_scoped_id(prev_id.as_str())
                            .is_some_and(|(local, _)| local.as_ref() == sid.as_str()));
                if !will_disambiguate {
                    return Err(DesignError::Validation(format!(
                        "duplicate SourceId `{sid}` in `{rel_path}` (`{prev_id}` and `{node_id}`)"
                    )));
                }
            }
        }
    }

    let mut import_state: BTreeMap<&str, u8> = BTreeMap::new();
    for rel_path in modules.keys() {
        if import_state.get(rel_path.as_str()).copied().unwrap_or(0) == 0 {
            detect_module_import_cycle(rel_path.as_str(), modules, &mut import_state)?;
        }
    }

    for (&node_id, &(rel_path, node)) in &all_nodes {
        let mut seen_children: BTreeSet<&NodeId> = BTreeSet::new();
        for child_id in &node.children {
            if !seen_children.insert(child_id) {
                return Err(DesignError::Validation(format!(
                    "duplicate child `{child_id}` listed in node `{node_id}` (`{rel_path}`)"
                )));
            }
            let Some((_, child_node)) = all_nodes.get(child_id) else {
                return Err(DesignError::Validation(format!(
                    "dangling child reference `{child_id}` in node `{node_id}` (`{rel_path}`)"
                )));
            };
            if child_node.parent.as_ref() != Some(node_id) {
                return Err(DesignError::Validation(format!(
                    "mismatched parent pointer on child `{child_id}`: expected Some(`{node_id}`), found `{:?}`",
                    child_node.parent
                )));
            }
        }

        if let Some(parent_id) = &node.parent {
            if let Some((_, parent_node)) = all_nodes.get(parent_id) {
                if !parent_node.children.contains(node_id) {
                    return Err(DesignError::Validation(format!(
                        "node `{node_id}` points to parent `{parent_id}` which does not list it in children"
                    )));
                }
            } else if !all_page_ids.contains_key(parent_id) {
                return Err(DesignError::Validation(format!(
                    "dangling parent reference `{parent_id}` on node `{node_id}` (`{rel_path}`)"
                )));
            }
        }
    }

    let mut visit_state: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for &node_id in all_nodes.keys() {
        if visit_state.get(node_id).copied().unwrap_or(0) == 0 {
            detect_child_cycle(node_id, &all_nodes, &mut visit_state)?;
        }
    }
    for &node_id in all_nodes.keys() {
        let mut chain: BTreeSet<&NodeId> = BTreeSet::new();
        chain.insert(node_id);
        let mut cur = all_nodes.get(node_id).and_then(|(_, n)| n.parent.as_ref());
        while let Some(parent_id) = cur {
            if !chain.insert(parent_id) {
                return Err(DesignError::Validation(format!(
                    "parent cycle detected involving node `{parent_id}`"
                )));
            }
            cur = all_nodes
                .get(parent_id)
                .and_then(|(_, n)| n.parent.as_ref());
        }
    }

    for (rel_path, module) in modules {
        for (node_id, node) in &module.document.nodes {
            if node.kind == NodeKind::Instance
                && let Some(comp_id) = &node.component_id
                && resolve_instance_component_id(comp_id, module, modules, &all_nodes).is_none()
            {
                return Err(DesignError::Validation(format!(
                    "dangling instance component_id `{comp_id}` on node `{node_id}` (`{rel_path}`)"
                )));
            }
        }
    }

    let mut comp_edges: BTreeMap<&NodeId, BTreeSet<&NodeId>> = BTreeMap::new();
    for (&comp_id, &(_, comp_node)) in &all_nodes {
        if !matches!(comp_node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            continue;
        }
        let edges = comp_edges.entry(comp_id).or_default();
        let mut seen_sub: BTreeSet<&NodeId> = BTreeSet::from([comp_id]);
        let mut stack: Vec<&NodeId> = comp_node.children.iter().collect();
        while let Some(desc_id) = stack.pop() {
            if !seen_sub.insert(desc_id) {
                continue;
            }
            let Some(&(desc_mod_path, desc_node)) = all_nodes.get(desc_id) else {
                continue;
            };
            if matches!(desc_node.kind, NodeKind::Component | NodeKind::ComponentSet) {
                edges.insert(desc_id);
            }
            if desc_node.kind == NodeKind::Instance
                && let Some(raw_target) = &desc_node.component_id
                && let Some(desc_mod) = modules.get(desc_mod_path)
                && let Some(target_comp_id) =
                    resolve_instance_component_id(raw_target, desc_mod, modules, &all_nodes)
            {
                edges.insert(target_comp_id);
            }
            for child_id in &desc_node.children {
                stack.push(child_id);
            }
        }
    }

    let mut comp_state: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for &comp_id in comp_edges.keys() {
        if comp_state.get(comp_id).copied().unwrap_or(0) == 0 {
            detect_component_instancing_cycle(comp_id, &comp_edges, &mut comp_state)?;
        }
    }

    let mut root_owner_page: BTreeMap<&NodeId, (&NodeId, &str)> = BTreeMap::new();
    for (rel_path, module) in modules {
        for page in &module.document.pages {
            let mut seen_roots: BTreeSet<&NodeId> = BTreeSet::new();
            for root_id in &page.root_children {
                if !seen_roots.insert(root_id) {
                    return Err(DesignError::Validation(format!(
                        "duplicate page root_children entry `{root_id}` in page `{}` (`{rel_path}`)",
                        page.id
                    )));
                }
                if !all_nodes.contains_key(root_id) {
                    return Err(DesignError::Validation(format!(
                        "dangling page root_children entry `{root_id}` in page `{}` (`{rel_path}`)",
                        page.id
                    )));
                }
                if let Some((prev_page, prev_mod)) =
                    root_owner_page.insert(root_id, (&page.id, rel_path.as_str()))
                {
                    return Err(DesignError::Validation(format!(
                        "shared page root_children entry `{root_id}` across page `{prev_page}` (`{prev_mod}`) and page `{}` (`{rel_path}`)",
                        page.id
                    )));
                }
            }
        }
    }

    let alias_tables: BTreeMap<&str, BTreeMap<&str, &str>> = modules
        .iter()
        .map(|(rel_path, module)| {
            let map = module
                .uses
                .iter()
                .map(|u| (u.alias.as_str(), u.module_path.as_str()))
                .collect();
            (rel_path.as_str(), map)
        })
        .collect();

    for (rel_path, module) in modules {
        for node in module.document.nodes.values() {
            for token in node_token_refs(node) {
                validate_token_ref_in_modules(token, rel_path, modules, &alias_tables)?;
            }
            for style_ref in node.style_refs.values() {
                validate_style_ref_in_modules(style_ref, rel_path, modules, &alias_tables)?;
            }
        }
        for style in module.document.styles.values() {
            for token in style_token_refs(style) {
                validate_token_ref_in_modules(token, rel_path, modules, &alias_tables)?;
            }
        }
        for token in page_token_refs(&module.document.pages) {
            validate_token_ref_in_modules(token, rel_path, modules, &alias_tables)?;
        }
        for col in module.document.collections.values() {
            for var_def in col.variables.values() {
                for val in var_def.values_by_mode.values() {
                    if let VariableValue::Alias { collection, name } = val {
                        let base = ref_base(name);
                        let raw = if collection.starts_with('$') {
                            Some(format!("{collection}.{name}"))
                        } else if collection.is_empty() && !name.is_empty() {
                            Some(name.clone())
                        } else if !collection.is_empty() {
                            let mod_aliases = alias_tables.get(rel_path.as_str());
                            let collection_is_alias =
                                mod_aliases.is_some_and(|m| m.contains_key(collection.as_str()));
                            let local_col = module
                                .document
                                .collections
                                .get(collection.as_str())
                                .or_else(|| {
                                    module
                                        .document
                                        .collections
                                        .values()
                                        .find(|c| c.name == *collection)
                                });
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
                                return Err(DesignError::Validation(format!(
                                    "dangling token alias `{}` in `{rel_path}`",
                                    shown_alias(collection, name)
                                )));
                            }
                        } else {
                            None
                        };
                        if let Some(raw_ref) = raw {
                            validate_token_ref_in_modules(
                                &raw_ref,
                                rel_path,
                                modules,
                                &alias_tables,
                            )?;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn is_wire_id_pair(s: &str) -> bool {
    let Some((left, right)) = s.split_once(':') else {
        return false;
    };
    !left.is_empty()
        && !right.is_empty()
        && left.bytes().all(|b| b.is_ascii_digit())
        && right.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn is_figma_wire_id(id: &str) -> bool {
    if is_wire_id_pair(id) {
        return true;
    }
    if let Some(rest) = id.strip_prefix('I') {
        let mut parts = rest.split(';');
        let Some(first) = parts.next() else {
            return false;
        };
        return is_wire_id_pair(first) && parts.all(is_wire_id_pair);
    }
    false
}

fn detect_module_import_cycle<'a>(
    rel_path: &'a str,
    modules: &'a BTreeMap<String, ParsedModule>,
    state: &mut BTreeMap<&'a str, u8>,
) -> DesignResult<()> {
    state.insert(rel_path, 1);
    if let Some(module) = modules.get(rel_path) {
        for use_decl in &module.uses {
            if let Some((dep_key, _)) = modules.get_key_value(use_decl.module_path.as_str()) {
                match state.get(dep_key.as_str()).copied().unwrap_or(0) {
                    1 => {
                        return Err(DesignError::Validation(format!(
                            "module import cycle detected involving `{dep_key}`"
                        )));
                    }
                    0 => detect_module_import_cycle(dep_key.as_str(), modules, state)?,
                    _ => {}
                }
            }
        }
    }
    state.insert(rel_path, 2);
    Ok(())
}

fn detect_component_instancing_cycle<'a>(
    comp_id: &'a NodeId,
    comp_edges: &BTreeMap<&'a NodeId, BTreeSet<&'a NodeId>>,
    state: &mut BTreeMap<&'a NodeId, u8>,
) -> DesignResult<()> {
    state.insert(comp_id, 1);
    if let Some(targets) = comp_edges.get(comp_id) {
        for &target in targets {
            match state.get(target).copied().unwrap_or(0) {
                1 => {
                    return Err(DesignError::Validation(format!(
                        "component instancing cycle detected involving `{target}`"
                    )));
                }
                0 => detect_component_instancing_cycle(target, comp_edges, state)?,
                _ => {}
            }
        }
    }
    state.insert(comp_id, 2);
    Ok(())
}

fn detect_child_cycle<'a>(
    node_id: &'a NodeId,
    all_nodes: &BTreeMap<&'a NodeId, (&'a str, &'a NodeRecord)>,
    state: &mut BTreeMap<&'a NodeId, u8>,
) -> DesignResult<()> {
    state.insert(node_id, 1);
    if let Some((_, node)) = all_nodes.get(node_id) {
        for child_id in &node.children {
            match state.get(child_id).copied().unwrap_or(0) {
                1 => {
                    return Err(DesignError::Validation(format!(
                        "cycle detected in node graph involving `{child_id}`"
                    )));
                }
                0 => detect_child_cycle(child_id, all_nodes, state)?,
                _ => {}
            }
        }
    }
    state.insert(node_id, 2);
    Ok(())
}

fn resolve_instance_component_id<'a>(
    comp_id: &NodeId,
    owner_module: &ParsedModule,
    modules: &'a BTreeMap<String, ParsedModule>,
    all_nodes: &BTreeMap<&'a NodeId, (&'a str, &'a NodeRecord)>,
) -> Option<&'a NodeId> {
    let is_comp =
        |target: &NodeRecord| matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet);
    if let Some((&resolved_id, (_, target))) = all_nodes.get_key_value(comp_id)
        && is_comp(target)
    {
        return Some(resolved_id);
    }
    if let Some((target_path, local)) = split_address(comp_id.as_str())
        && let Some(target_mod) = modules.get(target_path)
        && let Some((target_id, _)) = target_mod.document.nodes.iter().find(|(_, target)| {
            is_comp(target)
                && (target.id.as_str() == local
                    || local_id(&target.id).as_ref() == local
                    || target.source_id.as_ref().map(SourceId::as_str) == Some(local))
        })
    {
        return Some(target_id);
    }
    let qualified = comp_id
        .as_str()
        .split_once("::")
        .or_else(|| comp_id.as_str().split_once('.'));
    if let Some((alias, sym_name)) = qualified
        && let Some(use_decl) = owner_module.uses.iter().find(|u| u.alias == alias)
        && let Some(target_mod) = modules.get(&use_decl.module_path)
        && let Some((target_id, _)) = target_mod.document.nodes.iter().find(|(_, target)| {
            is_comp(target)
                && (target.name == sym_name
                    || target.id.as_str() == sym_name
                    || local_id(&target.id).as_ref() == sym_name
                    || target.source_id.as_ref().map(SourceId::as_str) == Some(sym_name))
        })
    {
        return Some(target_id);
    }
    if let Some((local_id_key, _)) = owner_module.document.nodes.iter().find(|(_, target)| {
        is_comp(target)
            && (local_id(&target.id).as_ref() == comp_id.as_str()
                || target.source_id.as_ref().map(SourceId::as_str) == Some(comp_id.as_str()))
    }) && let Some((&resolved_id, _)) = all_nodes.get_key_value(local_id_key)
    {
        return Some(resolved_id);
    }
    let mut source_matches = all_nodes.iter().filter_map(|(&resolved_id, (_, target))| {
        (is_comp(target)
            && target.source_id.as_ref().map(SourceId::as_str) == Some(comp_id.as_str()))
        .then_some(resolved_id)
    });
    let first = source_matches.next()?;
    source_matches.next().is_none().then_some(first)
}
