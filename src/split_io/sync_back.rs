use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, AssetStore, EditPlan, FilePrecondition, ModuleKind, NodeId, NodeKind,
    NodeRecord, OverrideValue, Paint, PaintKind, ParseMode, ParsedModule, PlannedFileDelete,
    PlannedFileWrite, SlotDecl, SourceId, SplitProject, UseDecl, VariableCollection, VariableValue,
    WireGuid,
};
use crate::lang::parser::parse_source;
use crate::linker::{
    classify_module_path, sha256_hex, validate_folder_dag_edge, validate_rel_module_path,
};
use crate::scene::tree::SLOT_ANCHOR_OVERRIDE_PREFIX;
use crate::split_io::split_import::{
    apply_promoted_components, build_component_name_index, has_extracted_ancestor,
    has_extracted_component_ancestor, is_top_level_on_page, merge_page_uses_preserving_ownership,
    merge_uses_preserving_aliases, page_uses_need_alias_update, resolve_canonical_asset_sha256,
    resolve_component_target_module, sanitized_asset_ext, should_extract_component,
};
use crate::split_io::{
    check_source_size, disambiguate_filename, precondition_for, require_existing_precondition,
    serialize_fig_envelope_sidecar,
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

    fn route_descendant(&mut self, node_id: &NodeId, visiting: &mut BTreeSet<NodeId>) -> String {
        if let Some(existing) = self.assigned_module.get(node_id) {
            return existing.clone();
        }
        if !visiting.insert(node_id.clone()) {
            return self.ensure_default_page_module();
        }

        let target = if let Some(node) = self.edited_doc.nodes.get(node_id)
            && let Some(parent_id) = &node.parent
            && self.edited_doc.nodes.contains_key(parent_id)
        {
            self.route_descendant(parent_id, visiting)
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
    sync_back_with_assets(edited_doc, project, None, existing_digests, formatter)
}

pub fn sync_back_with_assets(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    incoming_assets: Option<&AssetStore>,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    validate_manifest_and_edited_pages(edited_doc, project)?;

    let index = build_project_index(project);
    let existing_module_paths: BTreeSet<String> = project.modules.keys().cloned().collect();
    let preservation_ref = (edited_doc.preserved.is_some() || project.preservation.is_some())
        .then(|| "preservation/fig-envelope.json".to_owned());

    let used_screen_names = collect_used_stems("screens/", project, existing_digests);
    let used_component_names = collect_used_stems("components/", project, existing_digests);
    let mut used_page_names = collect_used_stems("pages/", project, existing_digests);

    let mut original_slots: BTreeMap<NodeId, Vec<SlotDecl>> = BTreeMap::new();
    for module in project.modules.values() {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        for (owner_id, decls) in &module.slots {
            original_slots
                .entry(owner_id.clone())
                .or_default()
                .extend(decls.iter().cloned());
        }
    }

    let mut updated_modules = project.modules.clone();
    for module in updated_modules.values_mut() {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        module.slots.clear();
        module.document.color_profile = edited_doc.color_profile;
        module.document.nodes.clear();
        module.document.pages.clear();
        module.document.collections.clear();
        module.document.styles.clear();
        module.document.code_connect.clear();
    }

    let mut active_page_id_to_module: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut root_child_to_page_module: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut claimed_page_modules: BTreeSet<String> = BTreeSet::new();
    let mut new_page_paths: Vec<String> = Vec::with_capacity(edited_doc.pages.len());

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

        if !claimed_page_modules.insert(target_path.clone()) {
            return Err(DesignError::Validation(format!(
                "multiple pages map to the same page module `{target_path}`"
            )));
        }
        new_page_paths.push(target_path.clone());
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

    let default_page_module = index
        .page_modules
        .first()
        .cloned()
        .or_else(|| active_page_id_to_module.values().next().cloned());

    let mut assigned_module: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut promoted_section_components: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    {
        let mut router = SyncRouter {
            edited_doc,
            updated_modules: &mut updated_modules,
            assigned_module: &mut assigned_module,
            default_page_module,
            used_screen_names,
            used_component_names,
            used_page_names,
            preservation_ref: preservation_ref.clone(),
        };

        // Phase 1: route extraction roots (components, top-level artboards) and top-level page roots.
        for (node_id, node) in &edited_doc.nodes {
            let inside_extracted_comp = has_extracted_component_ancestor(edited_doc, node_id);
            let existing = lookup_existing_module(node_id, node, edited_doc, &index);
            if !inside_extracted_comp && should_extract_component(edited_doc, node_id) {
                if !is_top_level_on_page(edited_doc, node_id)
                    && let Some(parent_id) = &node.parent
                    && edited_doc.nodes.contains_key(parent_id)
                {
                    promoted_section_components.insert(node_id.clone(), parent_id.clone());
                }
                let target = existing
                    .filter(|p| {
                        router
                            .updated_modules
                            .get(*p)
                            .is_some_and(|m| m.kind == ModuleKind::Component)
                    })
                    .cloned()
                    .unwrap_or_else(|| router.allocate_component_module(node));
                router.assigned_module.insert(node_id.clone(), target);
            } else if !has_extracted_ancestor(edited_doc, node_id)
                && node.is_artboard
                && is_top_level_on_page(edited_doc, node_id)
            {
                let target = existing
                    .filter(|p| {
                        router
                            .updated_modules
                            .get(*p)
                            .is_some_and(|m| m.kind == ModuleKind::Screen)
                    })
                    .cloned()
                    .unwrap_or_else(|| router.allocate_screen_module(node));
                router.assigned_module.insert(node_id.clone(), target);
            } else if is_top_level_on_page(edited_doc, node_id) {
                let target = node
                    .parent
                    .as_ref()
                    .and_then(|pid| active_page_id_to_module.get(pid))
                    .or_else(|| root_child_to_page_module.get(node_id))
                    .or_else(|| {
                        existing.filter(|p| {
                            router
                                .updated_modules
                                .get(*p)
                                .is_some_and(|m| m.kind == ModuleKind::Page)
                        })
                    })
                    .cloned()
                    .unwrap_or_else(|| router.ensure_default_page_module());
                router.assigned_module.insert(node_id.clone(), target);
            }
        }

        // Phase 2: migrate every child/descendant node to its edited parent's assigned module.
        let unrouted_ids: Vec<NodeId> = edited_doc
            .nodes
            .keys()
            .filter(|id| !router.assigned_module.contains_key(*id))
            .cloned()
            .collect();
        for node_id in unrouted_ids {
            let mut visiting = BTreeSet::new();
            router.route_descendant(&node_id, &mut visiting);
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
            let mut cloned = node.clone();
            let mut anchor_slot_names: Vec<String> = Vec::new();
            cloned.instance_overrides.retain(|ov| {
                if let Some(slot_name) = ov.target_path.strip_prefix(SLOT_ANCHOR_OVERRIDE_PREFIX) {
                    if !slot_name.is_empty() && !anchor_slot_names.iter().any(|s| s == slot_name) {
                        anchor_slot_names.push(slot_name.to_owned());
                    }
                    false
                } else {
                    true
                }
            });
            if matches!(module.kind, ModuleKind::Screen | ModuleKind::Component)
                && (cloned
                    .parent
                    .as_ref()
                    .is_some_and(|pid| active_page_id_to_module.contains_key(pid))
                    || promoted_section_components.contains_key(node_id))
            {
                cloned.parent = None;
            }
            let mut node_slots = original_slots.remove(node_id).unwrap_or_default();
            for decl in &mut node_slots {
                decl.default_children
                    .retain(|cid| cloned.children.contains(cid));
            }
            for slot_name in anchor_slot_names {
                if !node_slots.iter().any(|d| d.name == slot_name) {
                    node_slots.push(SlotDecl {
                        name: slot_name,
                        default_children: Vec::new(),
                    });
                }
            }
            if !node_slots.is_empty() {
                module.slots.insert(node_id.clone(), node_slots);
            }
            module.document.nodes.insert(node_id.clone(), cloned);
        }
    }

    apply_promoted_components(
        edited_doc,
        &promoted_section_components,
        &mut updated_modules,
        &mut assigned_module,
        &mut assigned_source_to_module,
    );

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

    wire_sync_uses(
        &mut updated_modules,
        &assigned_module,
        &assigned_source_to_module,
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
        let has_content = !module.document.nodes.is_empty()
            || !module.document.pages.is_empty()
            || !module.document.collections.is_empty()
            || !module.document.styles.is_empty()
            || !module.document.code_connect.is_empty()
            || !module.uses.is_empty();
        if has_content && formatted.trim().is_empty() {
            return Err(DesignError::Validation(format!(
                "formatter produced empty output for non-empty module `{rel_path}`"
            )));
        }
        check_source_size(formatted.len(), "MAX_SOURCE_BYTES")?;
        if !formatted.trim_start().starts_with('{') {
            let use_lossless = edited_doc.preserved.is_some()
                || project.preservation.is_some()
                || module.preservation_ref.is_some()
                || !project.manifest.rules.strict_ids
                || module
                    .document
                    .nodes
                    .values()
                    .any(|n| n.wire_guid.is_some() || is_figma_wire_id(n.id.as_str()))
                || module
                    .document
                    .pages
                    .iter()
                    .any(|p| is_figma_wire_id(p.id.as_str()));
            let reparse_mode = if use_lossless {
                ParseMode::LosslessImport
            } else {
                ParseMode::Strict
            };
            parse_source(&formatted, Some(rel_path), reparse_mode)?;
        }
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

    new_page_paths.retain(|p| !deleted_paths.contains(p));
    let mut new_page_root_order: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel_path in &new_page_paths {
        if let Some(module) = updated_modules.get(rel_path)
            && let Some(page) = module.document.pages.first()
            && !page.root_children.is_empty()
        {
            new_page_root_order.insert(
                rel_path.clone(),
                page.root_children
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect(),
            );
        }
    }
    let desired_color_profile = Some(edited_doc.color_profile);
    let page_root_order_changed = if project.manifest.page_root_order.is_empty() {
        any_page_needs_root_order(&updated_modules, &new_page_paths)
    } else {
        project.manifest.page_root_order != new_page_root_order
    };
    if project.manifest.pages != new_page_paths
        || project.manifest.color_profile != desired_color_profile
        || page_root_order_changed
    {
        let mut updated_manifest = project.manifest.clone();
        updated_manifest.pages = new_page_paths;
        updated_manifest.color_profile = desired_color_profile;
        updated_manifest.page_root_order = new_page_root_order;
        let manifest_toml = toml::to_string_pretty(&updated_manifest).map_err(|err| {
            DesignError::Codec(format!("failed to serialize akdesign.toml: {err}"))
        })?;
        writes.push(PlannedFileWrite {
            rel_path: "akdesign.toml".to_owned(),
            contents: manifest_toml.into_bytes(),
            precondition: precondition_for("akdesign.toml", existing_digests),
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

    if let Some(store) = incoming_assets {
        let preserved_ref = edited_doc
            .preserved
            .as_ref()
            .or(project.preservation.as_ref());
        let mut planned_assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for (key, bytes) in &store.blobs {
            let meta = store.meta.get(key);
            let canonical_sha = resolve_canonical_asset_sha256(key, bytes, meta, preserved_ref)?;
            let ext = sanitized_asset_ext(meta);
            let rel_path = format!("assets/{canonical_sha}.{ext}");
            let content_sha = sha256_hex(bytes);

            if project.assets.get(&canonical_sha) == Some(bytes.as_slice())
                || project.assets.get(key) == Some(bytes.as_slice())
            {
                continue;
            }
            if let Some(existing) = existing_digests.get(&rel_path) {
                if existing.sha256 == canonical_sha || existing.sha256 == content_sha {
                    continue;
                }
                return Err(DesignError::Validation(format!(
                    "incoming asset `{rel_path}` conflicts with existing file digest `{}`",
                    existing.sha256
                )));
            }
            if let Some(prev) = planned_assets.get(&rel_path) {
                if prev != bytes {
                    return Err(DesignError::Validation(format!(
                        "conflicting incoming assets map to `{rel_path}`"
                    )));
                }
                continue;
            }
            planned_assets.insert(rel_path.clone(), bytes.clone());
            writes.push(PlannedFileWrite {
                rel_path,
                contents: bytes.clone(),
                precondition: FilePrecondition::Absent,
            });
        }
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

fn collect_external_roots_from_uses<'a>(
    uses: &[&UseDecl],
    updated_modules: &'a BTreeMap<String, ParsedModule>,
    external_set: &BTreeSet<&NodeId>,
    capacity: usize,
) -> Vec<&'a NodeId> {
    let mut ordered = Vec::with_capacity(capacity);
    let mut seen: BTreeSet<&'a NodeId> = BTreeSet::new();
    for use_decl in uses {
        let Some(target_mod) = updated_modules.get(&use_decl.module_path) else {
            continue;
        };
        if !matches!(target_mod.kind, ModuleKind::Screen | ModuleKind::Component) {
            continue;
        }
        let mut mod_roots: Vec<(&str, &'a NodeId)> = target_mod
            .document
            .nodes
            .values()
            .filter(|n| external_set.contains(&n.id))
            .map(|n| (n.order_key.as_str(), &n.id))
            .collect();
        mod_roots.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
        for (_, id) in mod_roots {
            if seen.insert(id) {
                ordered.push(id);
            }
        }
    }
    ordered
}

fn any_page_needs_root_order(
    updated_modules: &BTreeMap<String, ParsedModule>,
    page_paths: &[String],
) -> bool {
    for rel_path in page_paths {
        let Some(module) = updated_modules.get(rel_path) else {
            continue;
        };
        let Some(page) = module.document.pages.first() else {
            continue;
        };
        if page.root_children.len() <= 1 {
            continue;
        }
        let mut seen_external = false;
        let mut external_roots: Vec<&NodeId> = Vec::new();
        for root_id in &page.root_children {
            if module.document.nodes.contains_key(root_id) {
                if seen_external {
                    return true;
                }
            } else {
                seen_external = true;
                external_roots.push(root_id);
            }
        }
        if external_roots.len() > 1 {
            let external_set: BTreeSet<&NodeId> = external_roots.iter().copied().collect();
            let current_uses: Vec<&UseDecl> = module.uses.iter().collect();
            let mut sorted_uses = current_uses.clone();
            sorted_uses.sort_by(|a, b| {
                a.alias
                    .cmp(&b.alias)
                    .then_with(|| a.module_path.cmp(&b.module_path))
            });
            if collect_external_roots_from_uses(
                &sorted_uses,
                updated_modules,
                &external_set,
                external_roots.len(),
            ) != external_roots
                || collect_external_roots_from_uses(
                    &current_uses,
                    updated_modules,
                    &external_set,
                    external_roots.len(),
                ) != external_roots
            {
                return true;
            }
        }
    }
    false
}

fn validate_manifest_and_edited_pages(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
) -> DesignResult<()> {
    let mut seen_manifest_page_modules: BTreeSet<&str> = BTreeSet::new();
    for entry in &project.manifest.pages {
        if entry.trim().is_empty() {
            return Err(DesignError::Validation(
                "empty page entry in project manifest".to_owned(),
            ));
        }
        if entry.contains('/') || entry.ends_with(".akdesign") {
            validate_rel_module_path(entry)
                .map_err(|err| DesignError::Validation(err.to_string()))?;
        }
        let matched_rel_path: Option<&str> =
            if let Some((path, module)) = project.modules.get_key_value(entry) {
                if module.kind != ModuleKind::Page {
                    return Err(DesignError::Validation(format!(
                        "manifest page entry `{entry}` has kind {:?}, expected Page",
                        module.kind
                    )));
                }
                Some(path.as_str())
            } else {
                project
                    .modules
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

fn lookup_existing_module<'a>(
    node_id: &NodeId,
    node: &NodeRecord,
    edited_doc: &AkDesignDocument,
    index: &'a ProjectIndex,
) -> Option<&'a String> {
    node.source_id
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
        })
}

pub fn validate_merged_modules(modules: &BTreeMap<String, ParsedModule>) -> DesignResult<()> {
    let mut all_nodes: BTreeMap<&NodeId, (&str, &NodeRecord)> = BTreeMap::new();
    let mut seen_source_ids: BTreeMap<&SourceId, (&str, &NodeId)> = BTreeMap::new();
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
            for tok in node.variable_bindings.fields.values() {
                validate_token_ref_in_modules(tok, rel_path, modules, &alias_tables)?;
            }
            for paint in &node.fills {
                validate_paint_token_refs(paint, rel_path, modules, &alias_tables)?;
            }
            for stroke in &node.strokes {
                validate_paint_token_refs(&stroke.paint, rel_path, modules, &alias_tables)?;
            }
            if let Some(text) = &node.text {
                if let Some(tok) = &text.default_style.color_token {
                    validate_token_ref_in_modules(tok, rel_path, modules, &alias_tables)?;
                }
                for run in &text.runs {
                    if let Some(tok) = &run.style.color_token {
                        validate_token_ref_in_modules(tok, rel_path, modules, &alias_tables)?;
                    }
                }
            }
            for ov in &node.instance_overrides {
                if let OverrideValue::Fills(paints) = &ov.value {
                    for paint in paints {
                        validate_paint_token_refs(paint, rel_path, modules, &alias_tables)?;
                    }
                }
            }
            for style_ref in node.style_refs.values() {
                validate_style_ref_in_modules(style_ref, rel_path, modules, &alias_tables)?;
            }
        }
        for style in module.document.styles.values() {
            for paint in &style.paints {
                validate_paint_token_refs(paint, rel_path, modules, &alias_tables)?;
            }
            if let Some(ts) = &style.text_style
                && let Some(tok) = &ts.color_token
            {
                validate_token_ref_in_modules(tok, rel_path, modules, &alias_tables)?;
            }
        }
        for col in module.document.collections.values() {
            for var_def in col.variables.values() {
                for val in var_def.values_by_mode.values() {
                    if let VariableValue::Alias { collection, name } = val {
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
                                && (col_def.variables.contains_key(name.as_str())
                                    || col_def.variables.values().any(|v| v.name == *name))
                            {
                                None
                            } else if name.starts_with('$') || name.contains('.') {
                                Some(name.clone())
                            } else {
                                return Err(DesignError::Validation(format!(
                                    "dangling token alias `{collection}.{name}` in `{rel_path}`"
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

fn is_figma_wire_id(id: &str) -> bool {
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

fn validate_paint_token_refs(
    paint: &Paint,
    module_path: &str,
    modules: &BTreeMap<String, ParsedModule>,
    alias_tables: &BTreeMap<&str, BTreeMap<&str, &str>>,
) -> DesignResult<()> {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => validate_token_ref_in_modules(tok, module_path, modules, alias_tables),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &stop.token_ref {
                    validate_token_ref_in_modules(tok, module_path, modules, alias_tables)?;
                }
            }
            Ok(())
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => Ok(()),
    }
}

fn validate_token_ref_in_modules(
    raw_ref: &str,
    module_path: &str,
    modules: &BTreeMap<String, ParsedModule>,
    alias_tables: &BTreeMap<&str, BTreeMap<&str, &str>>,
) -> DesignResult<()> {
    let (had_sigil, body) = match raw_ref.strip_prefix('$') {
        Some(s) => (true, s),
        None => (false, raw_ref),
    };
    if body.is_empty() {
        return Err(DesignError::Validation(format!(
            "dangling token reference `{raw_ref}` in `{module_path}`: empty token reference"
        )));
    }
    if let Some((prefix, rest)) = body.split_once('.') {
        if rest.is_empty() {
            return Err(DesignError::Validation(format!(
                "dangling token reference `{raw_ref}` in `{module_path}`: empty token name"
            )));
        }
        if let Some(&target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            let mut visited = BTreeSet::new();
            if find_token_in_module(target_path, rest, modules, &mut visited)?.is_some() {
                return Ok(());
            }
            return Err(DesignError::Validation(format!(
                "dangling token reference `{raw_ref}` in `{module_path}`: `{rest}` not found in `{target_path}`"
            )));
        }
        if !had_sigil {
            let mut visited = BTreeSet::new();
            if find_token_in_module(module_path, body, modules, &mut visited)?.is_some() {
                return Ok(());
            }
        }
        return Err(DesignError::Validation(format!(
            "dangling token reference `{raw_ref}` in `{module_path}`: unknown import alias `{prefix}`"
        )));
    }

    if !had_sigil {
        let mut visited = BTreeSet::new();
        if find_token_in_module(module_path, body, modules, &mut visited)?.is_some() {
            return Ok(());
        }
    }
    Err(DesignError::Validation(format!(
        "dangling token reference `{raw_ref}` in `{module_path}`: expected `$alias.token`"
    )))
}

fn find_token_in_module(
    target_path: &str,
    rest: &str,
    modules: &BTreeMap<String, ParsedModule>,
    visited: &mut BTreeSet<String>,
) -> DesignResult<Option<(String, String)>> {
    if !visited.insert(target_path.to_owned()) {
        return Ok(None);
    }
    let Some(target_module) = modules.get(target_path) else {
        return Ok(None);
    };

    let mut prefix_candidates: Vec<(usize, &str, &VariableCollection, &str)> = Vec::new();
    for (col_key, col) in &target_module.document.collections {
        if let Some(var_part) = rest
            .strip_prefix(col_key.as_str())
            .and_then(|s| s.strip_prefix('.'))
            && !var_part.is_empty()
        {
            prefix_candidates.push((col_key.len(), col_key.as_str(), col, var_part));
        }
        if col.name != *col_key
            && let Some(var_part) = rest
                .strip_prefix(col.name.as_str())
                .and_then(|s| s.strip_prefix('.'))
            && !var_part.is_empty()
        {
            prefix_candidates.push((col.name.len(), col_key.as_str(), col, var_part));
        }
    }
    prefix_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    for (_, col_key, col, var_part) in prefix_candidates {
        if col.variables.contains_key(var_part) {
            return Ok(Some((col_key.to_owned(), var_part.to_owned())));
        }
        if let Some((vk, _)) = col.variables.iter().find(|(_, v)| v.name == var_part) {
            return Ok(Some((col_key.to_owned(), vk.clone())));
        }
    }

    let mut direct_matches: Vec<(String, String)> = Vec::new();
    for (col_key, col) in &target_module.document.collections {
        if col.variables.contains_key(rest) {
            direct_matches.push((col_key.clone(), rest.to_owned()));
        } else if let Some((vk, _)) = col.variables.iter().find(|(_, v)| v.name == rest) {
            direct_matches.push((col_key.clone(), vk.clone()));
        }
    }
    if direct_matches.len() == 1 {
        return Ok(direct_matches.into_iter().next());
    }
    if direct_matches.len() > 1 {
        return Err(DesignError::Validation(format!(
            "ambiguous token `{rest}` in `{target_path}` matches multiple collections"
        )));
    }

    if target_module.kind == ModuleKind::Token {
        let mut transitive_matches: Vec<(String, String)> = Vec::new();
        for use_decl in &target_module.uses {
            if let Some(found) =
                find_token_in_module(&use_decl.module_path, rest, modules, visited)?
            {
                transitive_matches.push(found);
            }
        }
        if transitive_matches.len() == 1 {
            return Ok(transitive_matches.into_iter().next());
        }
        if transitive_matches.len() > 1 {
            return Err(DesignError::Validation(format!(
                "ambiguous re-exported token `{rest}` in `{target_path}`"
            )));
        }
    }

    Ok(None)
}

fn find_local_style_in_module(
    module_path: &str,
    style_name: &str,
    modules: &BTreeMap<String, ParsedModule>,
) -> Option<String> {
    let module = modules.get(module_path)?;
    if module.document.styles.contains_key(style_name) {
        return Some(style_name.to_owned());
    }
    module
        .document
        .styles
        .iter()
        .find(|(_, s)| s.name == style_name)
        .map(|(key, _)| key.clone())
}

fn find_style_in_module(
    target_path: &str,
    style_name: &str,
    modules: &BTreeMap<String, ParsedModule>,
    visited: &mut BTreeSet<String>,
) -> DesignResult<Option<String>> {
    if !visited.insert(target_path.to_owned()) {
        return Ok(None);
    }
    let Some(target_module) = modules.get(target_path) else {
        return Ok(None);
    };
    if target_module.document.styles.contains_key(style_name) {
        return Ok(Some(style_name.to_owned()));
    }
    if let Some((key, _)) = target_module
        .document
        .styles
        .iter()
        .find(|(_, s)| s.name == style_name)
    {
        return Ok(Some(key.clone()));
    }
    if target_module.kind == ModuleKind::Token {
        let mut transitive_matches: Vec<String> = Vec::new();
        for use_decl in &target_module.uses {
            if let Some(found) =
                find_style_in_module(&use_decl.module_path, style_name, modules, visited)?
            {
                transitive_matches.push(found);
            }
        }
        transitive_matches.sort();
        transitive_matches.dedup();
        if transitive_matches.len() == 1 {
            return Ok(transitive_matches.into_iter().next());
        }
        if transitive_matches.len() > 1 {
            return Err(DesignError::Validation(format!(
                "ambiguous re-exported style `{style_name}` in `{target_path}`"
            )));
        }
    }
    Ok(None)
}

fn validate_style_ref_in_modules(
    raw_ref: &str,
    module_path: &str,
    modules: &BTreeMap<String, ParsedModule>,
    alias_tables: &BTreeMap<&str, BTreeMap<&str, &str>>,
) -> DesignResult<()> {
    let (had_sigil, body) = match raw_ref.strip_prefix('@') {
        Some(s) => (true, s),
        None => (false, raw_ref),
    };
    if body.is_empty() {
        return Err(DesignError::Validation(format!(
            "dangling style reference `{raw_ref}` in `{module_path}`: empty style reference"
        )));
    }
    if let Some((prefix, style_name)) = body.split_once('.') {
        if style_name.is_empty() {
            return Err(DesignError::Validation(format!(
                "dangling style reference `{raw_ref}` in `{module_path}`: empty style name"
            )));
        }
        if let Some(&target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            if !modules.contains_key(target_path) {
                return Err(DesignError::Validation(format!(
                    "dangling style reference `{raw_ref}` in `{module_path}`: imported module `{target_path}` not loaded"
                )));
            }
            let mut visited = BTreeSet::new();
            if find_style_in_module(target_path, style_name, modules, &mut visited)?.is_some() {
                return Ok(());
            }
            return Err(DesignError::Validation(format!(
                "dangling style reference `{raw_ref}` in `{module_path}`: `{style_name}` not found in `{target_path}`"
            )));
        }
        if !had_sigil && find_local_style_in_module(module_path, body, modules).is_some() {
            return Ok(());
        }
        return Err(DesignError::Validation(format!(
            "dangling style reference `{raw_ref}` in `{module_path}`: unknown import alias `{prefix}`"
        )));
    }

    if !had_sigil && find_local_style_in_module(module_path, body, modules).is_some() {
        return Ok(());
    }
    Err(DesignError::Validation(format!(
        "dangling style reference `{raw_ref}` in `{module_path}`: expected `@alias.style`"
    )))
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
    if let Some((&resolved_id, (_, target))) = all_nodes.get_key_value(comp_id)
        && matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet)
    {
        return Some(resolved_id);
    }
    if let Some((&resolved_id, _)) = all_nodes.iter().find(|(_, (_, target))| {
        matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet)
            && target.source_id.as_ref().map(SourceId::as_str) == Some(comp_id.as_str())
    }) {
        return Some(resolved_id);
    }
    let qualified = comp_id
        .as_str()
        .split_once("::")
        .or_else(|| comp_id.as_str().split_once('.'));
    if let Some((alias, sym_name)) = qualified
        && let Some(use_decl) = owner_module.uses.iter().find(|u| u.alias == alias)
        && let Some(target_mod) = modules.get(&use_decl.module_path)
        && let Some((target_id, _)) = target_mod.document.nodes.iter().find(|(_, target)| {
            matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet)
                && (target.name == sym_name
                    || target.id.as_str() == sym_name
                    || target.source_id.as_ref().map(SourceId::as_str) == Some(sym_name))
        })
    {
        return Some(target_id);
    }
    None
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

struct TokenModuleIndex {
    collection_to_mod: BTreeMap<String, String>,
    collection_vars: BTreeMap<(String, String), String>,
    var_to_mod: BTreeMap<String, Option<String>>,
    style_to_mod: BTreeMap<String, String>,
    fallback_token_mod: Option<String>,
}

impl TokenModuleIndex {
    fn from_modules(modules: &BTreeMap<String, ParsedModule>) -> Self {
        let mut index = Self {
            collection_to_mod: BTreeMap::new(),
            collection_vars: BTreeMap::new(),
            var_to_mod: BTreeMap::new(),
            style_to_mod: BTreeMap::new(),
            fallback_token_mod: None,
        };
        for (rel_path, module) in modules {
            if module.kind != ModuleKind::Token {
                continue;
            }
            if index.fallback_token_mod.is_none() {
                index.fallback_token_mod = Some(rel_path.clone());
            }
            for (col_key, col) in &module.document.collections {
                index
                    .collection_to_mod
                    .entry(col_key.clone())
                    .or_insert_with(|| rel_path.clone());
                if !col.name.is_empty() {
                    index
                        .collection_to_mod
                        .entry(col.name.clone())
                        .or_insert_with(|| rel_path.clone());
                }
                for (var_key, var_def) in &col.variables {
                    index
                        .collection_vars
                        .entry((col_key.clone(), var_key.clone()))
                        .or_insert_with(|| rel_path.clone());
                    if !col.name.is_empty() {
                        index
                            .collection_vars
                            .entry((col.name.clone(), var_key.clone()))
                            .or_insert_with(|| rel_path.clone());
                    }
                    if !var_def.name.is_empty() {
                        index
                            .collection_vars
                            .entry((col_key.clone(), var_def.name.clone()))
                            .or_insert_with(|| rel_path.clone());
                        if !col.name.is_empty() {
                            index
                                .collection_vars
                                .entry((col.name.clone(), var_def.name.clone()))
                                .or_insert_with(|| rel_path.clone());
                        }
                    }
                    record_bare_var(&mut index.var_to_mod, var_key, rel_path);
                    if !var_def.name.is_empty() && var_def.name != *var_key {
                        record_bare_var(&mut index.var_to_mod, &var_def.name, rel_path);
                    }
                }
            }
            for (style_key, style) in &module.document.styles {
                index
                    .style_to_mod
                    .entry(style_key.clone())
                    .or_insert_with(|| rel_path.clone());
                if !style.name.is_empty() {
                    index
                        .style_to_mod
                        .entry(style.name.clone())
                        .or_insert_with(|| rel_path.clone());
                }
            }
        }
        index
    }

    fn lookup_exact_collection_var(&self, candidate: &str) -> Option<&str> {
        let mut best: Option<(usize, &str)> = None;
        for col_key in self.collection_to_mod.keys() {
            if col_key.is_empty() {
                continue;
            }
            let Some(var_part) = candidate
                .strip_prefix(col_key.as_str())
                .and_then(|tail| tail.strip_prefix('.'))
            else {
                continue;
            };
            if let Some(exact_mod) = self
                .collection_vars
                .get(&(col_key.clone(), var_part.to_owned()))
                && best.is_none_or(|(len, _)| col_key.len() > len)
            {
                best = Some((col_key.len(), exact_mod.as_str()));
            }
        }
        best.map(|(_, path)| path)
    }

    fn lookup_canonical_token(&self, candidate: &str) -> Option<&str> {
        if let Some(exact) = self.lookup_exact_collection_var(candidate) {
            return Some(exact);
        }
        if let Some(Some(path)) = self.var_to_mod.get(candidate) {
            return Some(path.as_str());
        }
        None
    }
}

fn record_bare_var(
    var_to_mod: &mut BTreeMap<String, Option<String>>,
    var_name: &str,
    rel_path: &str,
) {
    match var_to_mod.entry(var_name.to_owned()) {
        std::collections::btree_map::Entry::Vacant(e) => {
            e.insert(Some(rel_path.to_owned()));
        }
        std::collections::btree_map::Entry::Occupied(mut e) => {
            if e.get()
                .as_deref()
                .is_some_and(|existing| existing != rel_path)
            {
                e.insert(None);
            }
        }
    }
}

fn resolve_token_ref_target(
    raw: &str,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
) -> (String, Option<String>) {
    let clean = raw.strip_prefix('$').unwrap_or(raw);
    if clean.is_empty() {
        return (String::new(), None);
    }
    if let Some(path) = token_index.lookup_exact_collection_var(clean) {
        return (clean.to_owned(), Some(path.to_owned()));
    }
    if let Some((prefix, rest)) = clean.split_once('.')
        && let Some(alias_path) = existing_alias_to_path.get(prefix)
    {
        if let Some(found) = token_index.lookup_exact_collection_var(rest) {
            return (rest.to_owned(), Some(found.to_owned()));
        }
        if let Some(Some(found)) = token_index.var_to_mod.get(rest)
            && found == alias_path
        {
            return (rest.to_owned(), Some(found.clone()));
        }
        if alias_path.starts_with("tokens/") {
            return (rest.to_owned(), Some(alias_path.clone()));
        }
    }
    if let Some(found) = token_index.lookup_canonical_token(clean) {
        return (clean.to_owned(), Some(found.to_owned()));
    }
    (clean.to_owned(), None)
}

fn resolve_style_ref_target(
    raw: &str,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
) -> (String, Option<String>) {
    let clean = raw.strip_prefix('@').unwrap_or(raw);
    if clean.is_empty() {
        return (String::new(), None);
    }
    if let Some(path) = token_index.style_to_mod.get(clean) {
        return (clean.to_owned(), Some(path.clone()));
    }
    if let Some((prefix, rest)) = clean.split_once('.')
        && let Some(alias_path) = existing_alias_to_path.get(prefix)
    {
        if let Some(found) = token_index.style_to_mod.get(rest)
            && found == alias_path
        {
            return (rest.to_owned(), Some(found.clone()));
        }
        if alias_path.starts_with("tokens/") {
            return (rest.to_owned(), Some(alias_path.clone()));
        }
    }
    (clean.to_owned(), None)
}

fn collect_paint_token_modules(
    paint: &Paint,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    rel_path: &str,
    needed_paths: &mut BTreeSet<String>,
) {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => {
            if let (_, Some(def_mod)) =
                resolve_token_ref_target(tok, existing_alias_to_path, token_index)
                && def_mod != rel_path
            {
                needed_paths.insert(def_mod);
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &stop.token_ref
                    && let (_, Some(def_mod)) =
                        resolve_token_ref_target(tok, existing_alias_to_path, token_index)
                    && def_mod != rel_path
                {
                    needed_paths.insert(def_mod);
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

fn collect_node_token_and_style_modules(
    node: &NodeRecord,
    existing_alias_to_path: &BTreeMap<String, String>,
    token_index: &TokenModuleIndex,
    rel_path: &str,
    needed_paths: &mut BTreeSet<String>,
) {
    for val in node.variable_bindings.fields.values() {
        if let (_, Some(def_mod)) =
            resolve_token_ref_target(val, existing_alias_to_path, token_index)
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod);
        }
    }
    for paint in &node.fills {
        collect_paint_token_modules(
            paint,
            existing_alias_to_path,
            token_index,
            rel_path,
            needed_paths,
        );
    }
    for stroke in &node.strokes {
        collect_paint_token_modules(
            &stroke.paint,
            existing_alias_to_path,
            token_index,
            rel_path,
            needed_paths,
        );
    }
    if let Some(text) = &node.text {
        if let Some(tok) = &text.default_style.color_token
            && let (_, Some(def_mod)) =
                resolve_token_ref_target(tok, existing_alias_to_path, token_index)
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod);
        }
        for run in &text.runs {
            if let Some(tok) = &run.style.color_token
                && let (_, Some(def_mod)) =
                    resolve_token_ref_target(tok, existing_alias_to_path, token_index)
                && def_mod != rel_path
            {
                needed_paths.insert(def_mod);
            }
        }
    }
    for ov in &node.instance_overrides {
        if let OverrideValue::Fills(paints) = &ov.value {
            for paint in paints {
                collect_paint_token_modules(
                    paint,
                    existing_alias_to_path,
                    token_index,
                    rel_path,
                    needed_paths,
                );
            }
        }
    }
    for col_name in node.pinned_modes.keys() {
        if let Some(def_mod) = token_index
            .collection_to_mod
            .get(col_name)
            .or(token_index.fallback_token_mod.as_ref())
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod.clone());
        }
    }
    for style_val in node.style_refs.values() {
        if let (_, Some(def_mod)) =
            resolve_style_ref_target(style_val, existing_alias_to_path, token_index)
            && def_mod != rel_path
        {
            needed_paths.insert(def_mod);
        }
    }
}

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

fn wire_sync_uses(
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

        // Preserve live Page -> Page composition imports.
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
