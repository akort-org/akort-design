use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, EditPlan, FilePrecondition, ModuleKind, NodeId, NodeKind, NodeRecord,
    ParsedModule, PlannedFileDelete, PlannedFileWrite, SourceId, SplitProject, WireGuid,
};
use crate::split_io::split_import::merge_uses_preserving_aliases;
use crate::split_io::{
    check_source_size, disambiguate_filename, node_uses_tokens_or_styles, precondition_for,
    require_existing_precondition, serialize_fig_envelope_sidecar,
};
use crate::traits::DesignFormatter;

struct ProjectIndex {
    node_id_to_module: BTreeMap<NodeId, String>,
    source_id_to_module: BTreeMap<SourceId, String>,
    wire_guid_to_module: BTreeMap<WireGuid, String>,
    page_id_to_module: BTreeMap<NodeId, String>,
    page_name_to_module: BTreeMap<String, String>,
    collection_to_module: BTreeMap<String, String>,
    style_to_module: BTreeMap<String, String>,
    token_modules: Vec<String>,
    page_modules: Vec<String>,
}

struct SyncRouter<'a> {
    edited_doc: &'a AkDesignDocument,
    updated_modules: &'a mut BTreeMap<String, ParsedModule>,
    assigned_module: &'a mut BTreeMap<NodeId, String>,
    active_page_id_to_module: &'a BTreeMap<NodeId, String>,
    root_child_to_page_module: &'a BTreeMap<NodeId, String>,
    default_page_module: Option<String>,
    used_screen_names: BTreeSet<String>,
    used_component_names: BTreeSet<String>,
    used_page_names: BTreeSet<String>,
    preservation_ref: Option<String>,
}

impl SyncRouter<'_> {
    fn ensure_default_page_module(&mut self) -> String {
        if let Some(existing) = &self.default_page_module {
            return existing.clone();
        }
        let kebab = disambiguate_filename("main", &mut self.used_page_names);
        let rel_path = format!("pages/{kebab}.akdesign");
        self.updated_modules.insert(
            rel_path.clone(),
            new_empty_module(
                ModuleKind::Page,
                &rel_path,
                self.edited_doc,
                self.preservation_ref.clone(),
            ),
        );
        self.default_page_module = Some(rel_path.clone());
        rel_path
    }

    fn allocate_screen_module(&mut self, node: &NodeRecord) -> String {
        let label = if node.name.trim().is_empty() {
            node.id.as_str()
        } else {
            node.name.as_str()
        };
        let kebab = disambiguate_filename(label, &mut self.used_screen_names);
        let rel_path = format!("screens/{kebab}.akdesign");
        self.updated_modules.insert(
            rel_path.clone(),
            new_empty_module(
                ModuleKind::Screen,
                &rel_path,
                self.edited_doc,
                self.preservation_ref.clone(),
            ),
        );
        rel_path
    }

    fn allocate_component_module(&mut self, node: &NodeRecord) -> String {
        let label = if node.name.trim().is_empty() {
            node.id.as_str()
        } else {
            node.name.as_str()
        };
        let kebab = disambiguate_filename(label, &mut self.used_component_names);
        let rel_path = format!("components/{kebab}.akdesign");
        self.updated_modules.insert(
            rel_path.clone(),
            new_empty_module(
                ModuleKind::Component,
                &rel_path,
                self.edited_doc,
                self.preservation_ref.clone(),
            ),
        );
        rel_path
    }

    fn route_new_node(&mut self, node_id: &NodeId, visiting: &mut BTreeSet<NodeId>) -> String {
        if let Some(existing) = self.assigned_module.get(node_id) {
            return existing.clone();
        }
        if !visiting.insert(node_id.clone()) {
            return self.ensure_default_page_module();
        }

        let target = if let Some(node) = self.edited_doc.nodes.get(node_id) {
            let inside_extracted = has_component_or_artboard_ancestor(self.edited_doc, node_id);
            if !inside_extracted
                && matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
            {
                self.allocate_component_module(node)
            } else if !inside_extracted && node.is_artboard {
                self.allocate_screen_module(node)
            } else if let Some(parent_id) = &node.parent {
                if self.edited_doc.nodes.contains_key(parent_id) {
                    self.route_new_node(parent_id, visiting)
                } else if let Some(page_mod) = self.active_page_id_to_module.get(parent_id) {
                    page_mod.clone()
                } else if let Some(page_mod) = self.root_child_to_page_module.get(node_id) {
                    page_mod.clone()
                } else {
                    self.ensure_default_page_module()
                }
            } else if let Some(page_mod) = self.root_child_to_page_module.get(node_id) {
                page_mod.clone()
            } else {
                self.ensure_default_page_module()
            }
        } else {
            self.ensure_default_page_module()
        };

        visiting.remove(node_id);
        self.assigned_module.insert(node_id.clone(), target.clone());
        target
    }
}

pub fn sync_back(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    let index = build_project_index(project);
    let existing_module_paths: BTreeSet<String> = project.modules.keys().cloned().collect();
    let preservation_ref = (edited_doc.preserved.is_some() || project.preservation.is_some())
        .then(|| "preservation/fig-envelope.json".to_owned());

    let used_screen_names = collect_used_stems("screens/", project, existing_digests);
    let used_component_names = collect_used_stems("components/", project, existing_digests);
    let mut used_page_names = collect_used_stems("pages/", project, existing_digests);

    let mut updated_modules = project.modules.clone();
    for module in updated_modules.values_mut() {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        module.document.nodes.clear();
        module.document.pages.clear();
        module.document.collections.clear();
        module.document.styles.clear();
        module.document.code_connect.clear();
    }

    let mut active_page_id_to_module: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut root_child_to_page_module: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut claimed_page_modules: BTreeSet<String> = BTreeSet::new();

    for (idx, page) in edited_doc.pages.iter().enumerate() {
        let target_path = if let Some(path) = index.page_id_to_module.get(&page.id) {
            path.clone()
        } else if let Some(path) = index.page_name_to_module.get(&page.name)
            && !claimed_page_modules.contains(path)
        {
            path.clone()
        } else {
            let fallback_name = format!("page-{}", idx + 1);
            let label = if page.name.trim().is_empty() {
                fallback_name.as_str()
            } else {
                page.name.as_str()
            };
            let kebab = disambiguate_filename(label, &mut used_page_names);
            let rel_path = format!("pages/{kebab}.akdesign");
            updated_modules.insert(
                rel_path.clone(),
                new_empty_module(
                    ModuleKind::Page,
                    &rel_path,
                    edited_doc,
                    preservation_ref.clone(),
                ),
            );
            rel_path
        };

        claimed_page_modules.insert(target_path.clone());
        active_page_id_to_module.insert(page.id.clone(), target_path.clone());
        for root_id in &page.root_children {
            root_child_to_page_module
                .entry(root_id.clone())
                .or_insert_with(|| target_path.clone());
        }
        if let Some(page_mod) = updated_modules.get_mut(&target_path) {
            page_mod.document.pages.push(page.clone());
        }
    }

    let mut assigned_module: BTreeMap<NodeId, String> = BTreeMap::new();
    for (node_id, node) in &edited_doc.nodes {
        let matched = node
            .source_id
            .as_ref()
            .and_then(|sid| index.source_id_to_module.get(sid))
            .or_else(|| index.node_id_to_module.get(node_id))
            .or_else(|| {
                node.wire_guid
                    .and_then(|wg| index.wire_guid_to_module.get(&wg))
            })
            .or_else(|| {
                edited_doc
                    .preserved
                    .as_ref()
                    .and_then(|p| p.source_to_wire.get(node_id))
                    .and_then(|wg| index.wire_guid_to_module.get(wg))
            });
        if let Some(path) = matched {
            assigned_module.insert(node_id.clone(), path.clone());
        }
    }

    let default_page_module = index
        .page_modules
        .first()
        .cloned()
        .or_else(|| active_page_id_to_module.values().next().cloned());

    {
        let mut router = SyncRouter {
            edited_doc,
            updated_modules: &mut updated_modules,
            assigned_module: &mut assigned_module,
            active_page_id_to_module: &active_page_id_to_module,
            root_child_to_page_module: &root_child_to_page_module,
            default_page_module,
            used_screen_names,
            used_component_names,
            used_page_names,
            preservation_ref: preservation_ref.clone(),
        };
        let unrouted_ids: Vec<NodeId> = edited_doc
            .nodes
            .keys()
            .filter(|id| !router.assigned_module.contains_key(*id))
            .cloned()
            .collect();
        for node_id in unrouted_ids {
            let mut visiting = BTreeSet::new();
            router.route_new_node(&node_id, &mut visiting);
        }
    }

    let mut assigned_source_to_module: BTreeMap<String, String> = BTreeMap::new();
    for (node_id, node) in &edited_doc.nodes {
        if let Some(path) = assigned_module.get(node_id)
            && let Some(module) = updated_modules.get_mut(path)
        {
            if let Some(sid) = &node.source_id {
                assigned_source_to_module.insert(sid.as_str().to_owned(), path.clone());
            }
            module.document.nodes.insert(node_id.clone(), node.clone());
        }
    }

    let mut default_token_module = index.token_modules.first().cloned();
    for (name, collection) in &edited_doc.collections {
        let target_path = if let Some(path) = index.collection_to_module.get(name) {
            path.clone()
        } else if let Some(path) = &default_token_module {
            path.clone()
        } else {
            let rel_path = "tokens/tokens.akdesign".to_owned();
            updated_modules.insert(
                rel_path.clone(),
                new_empty_module(
                    ModuleKind::Token,
                    &rel_path,
                    edited_doc,
                    preservation_ref.clone(),
                ),
            );
            default_token_module = Some(rel_path.clone());
            rel_path
        };
        if let Some(module) = updated_modules.get_mut(&target_path) {
            module
                .document
                .collections
                .insert(name.clone(), collection.clone());
        }
    }

    for (name, style) in &edited_doc.styles {
        let target_path = if let Some(path) = index.style_to_module.get(name) {
            path.clone()
        } else if let Some(path) = &default_token_module {
            path.clone()
        } else {
            let rel_path = "tokens/tokens.akdesign".to_owned();
            updated_modules.insert(
                rel_path.clone(),
                new_empty_module(
                    ModuleKind::Token,
                    &rel_path,
                    edited_doc,
                    preservation_ref.clone(),
                ),
            );
            default_token_module = Some(rel_path.clone());
            rel_path
        };
        if let Some(module) = updated_modules.get_mut(&target_path) {
            module.document.styles.insert(name.clone(), style.clone());
        }
    }

    let first_screen = updated_modules
        .iter()
        .find(|(_, m)| m.kind == ModuleKind::Screen)
        .map(|(p, _)| p.clone());
    let first_page = updated_modules
        .iter()
        .find(|(_, m)| m.kind == ModuleKind::Page)
        .map(|(p, _)| p.clone());
    let first_any = updated_modules.keys().next().cloned();

    for (key, entry) in &edited_doc.code_connect {
        let target_path = assigned_module
            .get(&NodeId::new(entry.node_id.clone()))
            .or_else(|| assigned_source_to_module.get(&entry.node_id))
            .or_else(|| assigned_module.get(&NodeId::new(key.clone())))
            .or_else(|| assigned_source_to_module.get(key))
            .cloned()
            .or_else(|| first_screen.clone())
            .or_else(|| first_page.clone())
            .or_else(|| first_any.clone());
        if let Some(path) = target_path
            && let Some(module) = updated_modules.get_mut(&path)
        {
            module
                .document
                .code_connect
                .insert(key.clone(), entry.clone());
        }
    }

    let deleted_paths: BTreeSet<String> = updated_modules
        .iter()
        .filter(|(rel_path, module)| {
            existing_module_paths.contains(*rel_path)
                && matches!(
                    module.kind,
                    ModuleKind::Screen
                        | ModuleKind::Component
                        | ModuleKind::Token
                        | ModuleKind::Page
                )
                && module.document.nodes.is_empty()
                && module.document.collections.is_empty()
                && module.document.styles.is_empty()
                && module.document.pages.is_empty()
        })
        .map(|(rel_path, _)| rel_path.clone())
        .collect();

    for rel_path in &deleted_paths {
        updated_modules.remove(rel_path);
    }

    for module in updated_modules.values_mut() {
        module
            .uses
            .retain(|decl| !deleted_paths.contains(&decl.module_path));
    }

    let token_module_path = updated_modules
        .iter()
        .find(|(_, m)| m.kind == ModuleKind::Token)
        .map(|(p, _)| p.clone());
    wire_sync_uses(
        &mut updated_modules,
        &assigned_module,
        &assigned_source_to_module,
        token_module_path.as_deref(),
    );

    validate_merged_modules(&updated_modules)?;

    let mut deletes = Vec::with_capacity(deleted_paths.len());
    for rel_path in &deleted_paths {
        let precondition = require_existing_precondition(rel_path, existing_digests)?;
        deletes.push(PlannedFileDelete {
            rel_path: rel_path.clone(),
            precondition,
        });
    }

    let mut writes = Vec::new();
    for (rel_path, module) in &updated_modules {
        if project.modules.get(rel_path) == Some(module) {
            continue;
        }
        let formatted = formatter.format_module(module)?;
        check_source_size(formatted.len(), "MAX_SOURCE_BYTES")?;
        let precondition = if existing_module_paths.contains(rel_path) {
            require_existing_precondition(rel_path, existing_digests)?
        } else {
            FilePrecondition::Absent
        };
        writes.push(PlannedFileWrite {
            rel_path: rel_path.clone(),
            contents: formatted.into_bytes(),
            precondition,
        });
    }

    if let Some(preserved) = edited_doc
        .preserved
        .as_ref()
        .or(project.preservation.as_ref())
    {
        let sidecar_rel = "preservation/fig-envelope.json";
        let sidecar_bytes = serialize_fig_envelope_sidecar(preserved, edited_doc)?;
        let precondition = if project.preservation.is_some() {
            require_existing_precondition(sidecar_rel, existing_digests)?
        } else {
            precondition_for(sidecar_rel, existing_digests)
        };
        writes.push(PlannedFileWrite {
            rel_path: sidecar_rel.to_owned(),
            contents: sidecar_bytes,
            precondition,
        });
    }

    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    deletes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(EditPlan {
        description: format!(
            "sync back edits into split project `{}`",
            project.manifest.name
        ),
        writes,
        deletes,
    })
}

pub fn validate_merged_modules(modules: &BTreeMap<String, ParsedModule>) -> DesignResult<()> {
    let mut all_nodes: BTreeMap<&NodeId, (&str, &NodeRecord)> = BTreeMap::new();
    let mut seen_source_ids: BTreeMap<&SourceId, (&str, &NodeId)> = BTreeMap::new();
    let mut all_page_ids: BTreeSet<&NodeId> = BTreeSet::new();

    for (rel_path, module) in modules {
        for page in &module.document.pages {
            all_page_ids.insert(&page.id);
        }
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
                && let Some((prev_mod, prev_id)) =
                    seen_source_ids.insert(sid, (rel_path.as_str(), node_id))
            {
                return Err(DesignError::Validation(format!(
                    "duplicate SourceId `{sid}` across `{prev_mod}` (`{prev_id}`) and `{rel_path}` (`{node_id}`)"
                )));
            }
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
            } else if !all_page_ids.contains(parent_id) {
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
                && !instance_component_resolves(comp_id, module, modules, &all_nodes)
            {
                return Err(DesignError::Validation(format!(
                    "dangling instance component_id `{comp_id}` on node `{node_id}` (`{rel_path}`)"
                )));
            }
        }
    }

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
            }
        }
    }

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

fn instance_component_resolves(
    comp_id: &NodeId,
    owner_module: &ParsedModule,
    modules: &BTreeMap<String, ParsedModule>,
    all_nodes: &BTreeMap<&NodeId, (&str, &NodeRecord)>,
) -> bool {
    if let Some((_, target)) = all_nodes.get(comp_id)
        && matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet)
    {
        return true;
    }
    if all_nodes.values().any(|(_, target)| {
        matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet)
            && target.source_id.as_ref().map(SourceId::as_str) == Some(comp_id.as_str())
    }) {
        return true;
    }
    if let Some((alias, sym_name)) = comp_id.as_str().split_once('.')
        && let Some(use_decl) = owner_module.uses.iter().find(|u| u.alias == alias)
        && let Some(target_mod) = modules.get(&use_decl.module_path)
    {
        return target_mod.document.nodes.values().any(|target| {
            matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet)
                && (target.name == sym_name
                    || target.id.as_str() == sym_name
                    || target.source_id.as_ref().map(SourceId::as_str) == Some(sym_name))
        });
    }
    false
}

fn build_project_index(project: &SplitProject) -> ProjectIndex {
    let mut index = ProjectIndex {
        node_id_to_module: BTreeMap::new(),
        source_id_to_module: BTreeMap::new(),
        wire_guid_to_module: BTreeMap::new(),
        page_id_to_module: BTreeMap::new(),
        page_name_to_module: BTreeMap::new(),
        collection_to_module: BTreeMap::new(),
        style_to_module: BTreeMap::new(),
        token_modules: Vec::new(),
        page_modules: Vec::new(),
    };

    for (rel_path, module) in &project.modules {
        if module.kind == ModuleKind::Token || rel_path.starts_with("tokens/") {
            index.token_modules.push(rel_path.clone());
        }
        if module.kind == ModuleKind::Page || rel_path.starts_with("pages/") {
            index.page_modules.push(rel_path.clone());
        }
        for page in &module.document.pages {
            index
                .page_id_to_module
                .entry(page.id.clone())
                .or_insert_with(|| rel_path.clone());
            if !page.name.is_empty() {
                index
                    .page_name_to_module
                    .entry(page.name.clone())
                    .or_insert_with(|| rel_path.clone());
            }
        }
        for (node_id, node) in &module.document.nodes {
            index
                .node_id_to_module
                .entry(node_id.clone())
                .or_insert_with(|| rel_path.clone());
            if let Some(sid) = &node.source_id {
                index
                    .source_id_to_module
                    .entry(sid.clone())
                    .or_insert_with(|| rel_path.clone());
            }
            if let Some(wg) = node.wire_guid {
                index
                    .wire_guid_to_module
                    .entry(wg)
                    .or_insert_with(|| rel_path.clone());
            }
            if let Some(wg) = project
                .preservation
                .as_ref()
                .and_then(|p| p.source_to_wire.get(node_id).copied())
            {
                index
                    .wire_guid_to_module
                    .entry(wg)
                    .or_insert_with(|| rel_path.clone());
            }
        }
        for coll_name in module.document.collections.keys() {
            index
                .collection_to_module
                .entry(coll_name.clone())
                .or_insert_with(|| rel_path.clone());
        }
        for style_name in module.document.styles.keys() {
            index
                .style_to_module
                .entry(style_name.clone())
                .or_insert_with(|| rel_path.clone());
        }
    }

    index
}

fn collect_used_stems(
    prefix: &str,
    project: &SplitProject,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    for path in project.modules.keys().chain(existing_digests.keys()) {
        if let Some(rest) = path.strip_prefix(prefix)
            && let Some(stem) = rest.strip_suffix(".akdesign")
            && !stem.contains('/')
        {
            used.insert(stem.to_owned());
        }
    }
    used
}

fn new_empty_module(
    kind: ModuleKind,
    rel_path: &str,
    doc: &AkDesignDocument,
    preservation_ref: Option<String>,
) -> ParsedModule {
    ParsedModule {
        kind,
        rel_path: rel_path.to_owned(),
        uses: Vec::new(),
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: AkDesignDocument {
            name: doc.name.clone(),
            version: doc.version,
            color_profile: doc.color_profile,
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref,
    }
}

fn has_component_or_artboard_ancestor(doc: &AkDesignDocument, node_id: &NodeId) -> bool {
    let mut visited = BTreeSet::new();
    let mut current = doc.nodes.get(node_id).and_then(|n| n.parent.as_ref());
    while let Some(parent_id) = current {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        let Some(parent_node) = doc.nodes.get(parent_id) else {
            break;
        };
        if matches!(
            parent_node.kind,
            NodeKind::Component | NodeKind::ComponentSet
        ) || parent_node.is_artboard
        {
            return true;
        }
        current = parent_node.parent.as_ref();
    }
    false
}

fn wire_sync_uses(
    modules: &mut BTreeMap<String, ParsedModule>,
    node_to_module: &BTreeMap<NodeId, String>,
    source_to_module: &BTreeMap<String, String>,
    token_module_path: Option<&str>,
) {
    let module_keys: Vec<String> = modules.keys().cloned().collect();
    for rel_path in module_keys {
        let Some(module) = modules.get(&rel_path) else {
            continue;
        };
        if module.kind == ModuleKind::Token {
            continue;
        }
        let mut needed_paths: BTreeSet<String> = BTreeSet::new();
        if let Some(tok_path) = token_module_path
            && tok_path != rel_path
            && module
                .document
                .nodes
                .values()
                .any(node_uses_tokens_or_styles)
            && !module
                .uses
                .iter()
                .any(|u| u.module_path.starts_with("tokens/"))
        {
            needed_paths.insert(tok_path.to_owned());
        }

        for node in module.document.nodes.values() {
            if node.kind == NodeKind::Instance
                && let Some(comp_id) = &node.component_id
            {
                let target_mod = node_to_module
                    .get(comp_id)
                    .or_else(|| source_to_module.get(comp_id.as_str()));
                if let Some(path) = target_mod
                    && path != &rel_path
                {
                    needed_paths.insert(path.clone());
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

        for page in &module.document.pages {
            for root_id in &page.root_children {
                if let Some(target_mod) = node_to_module.get(root_id)
                    && target_mod != &rel_path
                {
                    needed_paths.insert(target_mod.clone());
                }
            }
        }

        if let Some(module_mut) = modules.get_mut(&rel_path) {
            let has_missing_use = needed_paths
                .iter()
                .any(|path| !module_mut.uses.iter().any(|u| &u.module_path == path));
            if has_missing_use {
                merge_uses_preserving_aliases(&mut module_mut.uses, &needed_paths);
            }
        }
    }
}
