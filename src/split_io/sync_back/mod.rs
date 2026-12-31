mod page_tokens;
mod plan;
mod rewrite;
mod route;
mod validate;

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, AssetStore, EditPlan, ModuleKind, NodeId, ParseMode, SlotDecl, SplitProject,
    VariableCollection, local_id, split_scoped_id,
};
use crate::lang::parser::parse_source_with_limits;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::scope::{localize_modules, scope_modules};
use crate::scene::tree::SLOT_ANCHOR_OVERRIDE_PREFIX;
use crate::source_path::SOURCE_EXT;
use crate::split_io::split_import::{
    BudgetedEditPlan, ComponentPlaces, apply_promoted_components, child_order_around,
    is_top_level_on_page, validate_document_budgets_with_limits,
};
use crate::split_io::{TOKENS_MODULE, UniqueSourceIndex, disambiguate_filename};
use crate::traits::DesignFormatter;

use self::page_tokens::PageTokens;
use self::plan::{SyncBackPlanState, any_page_needs_root_order, build_sync_back_edit_plan};
use self::rewrite::wire_sync_uses;
use self::route::{SyncRouter, build_project_index, collect_used_stems, new_empty_module};
use self::validate::{
    lookup_existing_module, validate_manifest_and_edited_pages,
    validate_merged_modules_pre_localize, validate_per_module_source_ids,
};

pub use self::validate::validate_merged_modules;

pub(super) fn reparse_formatted_module(
    formatted: &str,
    rel_path: &str,
    reparse_mode: ParseMode,
    limits: &DesignLimits,
) -> DesignResult<()> {
    parse_source_with_limits(formatted, Some(rel_path), reparse_mode, limits)?;
    Ok(())
}

/// Restores project-side `NumberSemantic` metadata that a `.fig` cannot carry, so an incoming
/// `None` never clears a local annotation. An incoming `Some` is kept as is.
fn carry_local_semantics(name: &str, incoming: &mut VariableCollection, project: &SplitProject) {
    let locals: Vec<&VariableCollection> = project
        .modules
        .values()
        .filter_map(|module| module.document.collections.get(name))
        .collect();
    for (var_key, var_def) in &mut incoming.variables {
        if var_def.semantic.is_none() {
            var_def.semantic = locals
                .iter()
                .filter_map(|local| local.variables.get(var_key))
                .filter(|local| local.var_type == var_def.var_type)
                .find_map(|local| local.semantic);
        }
    }
}

/// Like [`sync_back_with_budget`], which also reports the diagnostics that this plan lacks.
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
    sync_back_with_limits(
        edited_doc,
        project,
        incoming_assets,
        existing_digests,
        formatter,
        &DesignLimits::default(),
    )
}

pub fn sync_back_with_limits(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    incoming_assets: Option<&AssetStore>,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    limits: &DesignLimits,
) -> DesignResult<EditPlan> {
    let budget = RequestMemoryBudget::new(limits.clamped_to_hard_ceilings().max_peak_request_bytes);
    sync_back_with_budget(
        edited_doc,
        project,
        incoming_assets,
        existing_digests,
        formatter,
        limits,
        &budget,
    )
    .map(|budgeted| budgeted.plan)
}

pub fn sync_back_with_budget(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    incoming_assets: Option<&AssetStore>,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<BudgetedEditPlan> {
    let clamped = limits.clamped_to_hard_ceilings();
    let limits = &clamped;
    validate_document_budgets_with_limits(edited_doc, limits)?;

    let scoped = scope_modules(
        &project.modules,
        &project.manifest,
        project.preservation.as_deref(),
    )?;
    let working_modules = scoped.as_ref().map_or(&project.modules, |s| &s.modules);
    let working_manifest = scoped.as_ref().map_or(&project.manifest, |s| &s.manifest);

    validate_manifest_and_edited_pages(edited_doc, working_manifest, working_modules)?;

    let index = build_project_index(working_modules, project.preservation.as_deref());
    let existing_module_paths: BTreeSet<String> = working_modules.keys().cloned().collect();
    let preservation_ref = (edited_doc.preserved.is_some() || project.preservation.is_some())
        .then(|| "preservation/fig-envelope.json".to_owned());

    let used_screen_names = collect_used_stems("screens/", working_modules, existing_digests);
    let used_component_names = collect_used_stems("components/", working_modules, existing_digests);
    let mut used_page_names = collect_used_stems("pages/", working_modules, existing_digests);

    let mut original_slots: BTreeMap<NodeId, Vec<SlotDecl>> = BTreeMap::new();
    let mut original_slots_by_file_local: BTreeMap<(String, String), Vec<SlotDecl>> =
        BTreeMap::new();
    for (rel_path, module) in working_modules {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        for (owner_id, decls) in &module.slots {
            original_slots
                .entry(owner_id.clone())
                .or_default()
                .extend(decls.iter().cloned());
            original_slots_by_file_local
                .entry((rel_path.clone(), local_id(owner_id).into_owned()))
                .or_default()
                .extend(decls.iter().cloned());
        }
    }

    let mut updated_modules = working_modules.clone();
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
    let page_tokens = PageTokens::new(edited_doc, project);
    let mut diagnostics = Vec::new();

    for (idx, page) in edited_doc.pages.iter().enumerate() {
        let target_path = if let Some(path) = index.page_id_to_module.get(&page.id) {
            path.clone()
        } else if let Some((local, rel_path)) = split_scoped_id(page.id.as_str())
            && let Some(path) = index
                .page_file_local_to_module
                .get(&(rel_path, local.into_owned()))
        {
            path.clone()
        } else if let Some(file) = edited_doc
            .provenance
            .as_ref()
            .and_then(|prov| prov.node_sources.get(&page.id))
            .map(|span| span.file.as_str())
            .filter(|file| !file.is_empty())
            && let Some(path) = index
                .page_file_local_to_module
                .get(&(file.to_owned(), local_id(&page.id).into_owned()))
        {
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
            let rel_path = format!("pages/{kebab}{SOURCE_EXT}");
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
            let old_pages = working_modules.get(&target_path);
            let old_pages = old_pages.map_or(&[][..], |own| &own.document.pages);
            let authored = old_pages
                .iter()
                .find(|own| own.id == page.id)
                .or_else(|| {
                    old_pages
                        .iter()
                        .find(|own| local_id(&own.id) == local_id(&page.id))
                })
                .or_else(|| old_pages.iter().find(|own| own.name == page.name));
            let page = page_tokens.restore(page, authored, &mut diagnostics);
            page_mod.document.pages.push(page);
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
            places: ComponentPlaces::new(edited_doc, limits.max_ast_depth),
            max_ast_depth: limits.max_ast_depth,
        };

        // Route extraction roots (components, top-level artboards) and top-level page roots.
        for (node_id, node) in &edited_doc.nodes {
            let inside_extracted_comp = router.has_extracted_component_ancestor(node_id)?;
            let existing = lookup_existing_module(node_id, node, edited_doc, &index);
            if !inside_extracted_comp && router.should_extract_component(node_id)? {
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
            } else if !router.has_extracted_ancestor(node_id)?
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

        // Migrate every child/descendant node to its edited parent's assigned module.
        let unrouted_ids: Vec<NodeId> = edited_doc
            .nodes
            .keys()
            .filter(|id| !router.assigned_module.contains_key(*id))
            .cloned()
            .collect();
        for node_id in unrouted_ids {
            let mut visiting = BTreeSet::new();
            router.route_descendant(&node_id, &mut visiting)?;
        }
    }

    let mut assigned_source_to_module = UniqueSourceIndex::default();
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
            let mut node_slots = original_slots
                .remove(node_id)
                .or_else(|| {
                    original_slots_by_file_local
                        .remove(&(path.clone(), local_id(node_id).into_owned()))
                })
                .unwrap_or_default();
            for decl in &mut node_slots {
                decl.default_children = decl
                    .default_children
                    .iter()
                    .filter_map(|cid| {
                        if cloned.children.contains(cid) {
                            Some(cid.clone())
                        } else {
                            let target_local = local_id(cid);
                            cloned
                                .children
                                .iter()
                                .find(|child| local_id(child) == target_local)
                                .cloned()
                        }
                    })
                    .collect();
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
            let rel_path = TOKENS_MODULE.to_owned();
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
            let mut collection = collection.clone();
            carry_local_semantics(name, &mut collection, project);
            module.document.collections.insert(name.clone(), collection);
        }
    }

    for (name, style) in &edited_doc.styles {
        let target_path = if let Some(path) = index.style_to_module.get(name) {
            path.clone()
        } else if let Some(path) = &default_token_module {
            path.clone()
        } else {
            let rel_path = TOKENS_MODULE.to_owned();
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

    let emitted_nodes: usize = updated_modules
        .values()
        .map(|m| m.document.nodes.len())
        .sum();
    if emitted_nodes > limits.max_nodes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: emitted_nodes as u64,
            max: limits.max_nodes as u64,
        });
    }

    wire_sync_uses(
        &mut updated_modules,
        &assigned_module,
        &assigned_source_to_module,
    );

    validate_merged_modules_pre_localize(&updated_modules)?;

    new_page_paths.retain(|p| !deleted_paths.contains(p));
    // Beside a preserved file, a manifest without the list means that an older version wrote it.
    let needs_root_order = edited_doc.preserved.is_some()
        || any_page_needs_root_order(&updated_modules, &new_page_paths);
    let mut raw_page_root_order: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel_path in &new_page_paths {
        if let Some(module) = updated_modules.get(rel_path)
            && let Some(page) = module.document.pages.first()
            && !page.root_children.is_empty()
        {
            raw_page_root_order.insert(
                rel_path.clone(),
                page.root_children
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect(),
            );
        }
    }
    let raw_child_order = child_order_around(edited_doc, &promoted_section_components);

    let localize_report = localize_modules(&mut updated_modules);
    diagnostics.extend(localize_report.to_diagnostics());
    validate_per_module_source_ids(&updated_modules)?;

    let new_page_root_order: BTreeMap<String, Vec<String>> = raw_page_root_order
        .into_iter()
        .map(|(rel_path, items)| {
            (
                rel_path,
                items
                    .iter()
                    .map(|id| localize_report.format_manifest_id(id))
                    .collect(),
            )
        })
        .collect();
    let child_order: BTreeMap<String, Vec<String>> = raw_child_order
        .into_iter()
        .map(|(parent_id, items)| {
            (
                localize_report.format_manifest_id(&parent_id),
                items
                    .iter()
                    .map(|id| localize_report.format_manifest_id(id))
                    .collect(),
            )
        })
        .collect();

    build_sync_back_edit_plan(
        edited_doc,
        project,
        incoming_assets,
        existing_digests,
        formatter,
        SyncBackPlanState {
            updated_modules: &updated_modules,
            existing_module_paths: &existing_module_paths,
            deleted_paths: &deleted_paths,
            new_page_paths,
            new_page_root_order,
            needs_root_order,
            child_order,
            diagnostics,
        },
        limits,
        budget,
    )
}
