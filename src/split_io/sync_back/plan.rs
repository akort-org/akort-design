use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, EditPlan, FilePrecondition, ModuleKind,
    NodeId, PageMeta, ParseMode, ParsedModule, PlannedFileDelete, PlannedFileWrite, SplitProject,
    UseDecl, VariableCollection,
};
use crate::limits::{DesignLimits, RequestMemoryBudget, ReservationHandle};
use crate::linker::graph::is_synthetic_default_page;
use crate::linker::strip_collection_prefix;
use crate::split_io::split_import::{BudgetedEditPlan, SeenAssets, resolve_store_assets};
use crate::split_io::{
    check_source_size_with_limit, precondition_for, require_existing_precondition,
    serialize_sync_back_fig_envelope_sidecar,
};
use crate::traits::DesignFormatter;
use crate::vcs::token_refs::{ref_base, shown_ref};

use super::reparse_formatted_module;
use super::validate::is_figma_wire_id;

pub(super) struct SyncBackPlanState<'a> {
    pub updated_modules: &'a BTreeMap<String, ParsedModule>,
    pub existing_module_paths: &'a BTreeSet<String>,
    pub deleted_paths: &'a BTreeSet<String>,
    pub new_page_paths: Vec<String>,
    pub new_page_root_order: BTreeMap<String, Vec<String>>,
    pub needs_root_order: bool,
    pub child_order: BTreeMap<String, Vec<String>>,
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_sync_back_edit_plan(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    incoming_assets: Option<&AssetStore>,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    state: SyncBackPlanState<'_>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<BudgetedEditPlan> {
    let SyncBackPlanState {
        updated_modules,
        existing_module_paths,
        deleted_paths,
        new_page_paths,
        new_page_root_order,
        needs_root_order,
        child_order,
        diagnostics,
    } = state;

    let mut deletes = Vec::with_capacity(deleted_paths.len());
    for rel_path in deleted_paths {
        let precondition = require_existing_precondition(rel_path, existing_digests)?;
        deletes.push(PlannedFileDelete {
            rel_path: rel_path.clone(),
            precondition,
        });
    }

    let mut writes = Vec::new();
    let mut guard = ReservationHandle::empty();
    for (rel_path, module) in updated_modules {
        if project
            .modules
            .get(rel_path)
            .is_some_and(|orig| module_unchanged(orig, module))
        {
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
        check_source_size_with_limit(formatted.len(), limits.max_source_bytes, "MAX_SOURCE_BYTES")?;
        if !formatted.trim_start().starts_with('{') {
            let preserved = edited_doc.preserved.is_some() || project.preservation.is_some();
            let use_lossless = module.keeps_file_ids(preserved, &project.manifest.rules)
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
            reparse_formatted_module(&formatted, rel_path, reparse_mode, limits)?;
        }
        let precondition = if existing_module_paths.contains(rel_path) {
            require_existing_precondition(rel_path, existing_digests)?
        } else {
            FilePrecondition::Absent
        };
        guard.push(budget.try_reserve(formatted.capacity())?);
        writes.push(PlannedFileWrite {
            rel_path: rel_path.clone(),
            contents: formatted.into_bytes(),
            precondition,
            stream_source: None,
        });
    }

    let desired_color_profile = Some(edited_doc.color_profile);
    let page_root_order_changed = if project.manifest.page_root_order.is_empty() {
        needs_root_order
    } else {
        project.manifest.page_root_order != new_page_root_order
    };
    if project.manifest.pages != new_page_paths
        || project.manifest.color_profile != desired_color_profile
        || page_root_order_changed
        || project.manifest.child_order != child_order
    {
        let mut updated_manifest = project.manifest.clone();
        updated_manifest.pages = new_page_paths;
        updated_manifest.color_profile = desired_color_profile;
        updated_manifest.page_root_order = new_page_root_order;
        updated_manifest.child_order = child_order;
        let manifest_toml = toml::to_string_pretty(&updated_manifest).map_err(|err| {
            DesignError::Codec(format!("failed to serialize akdesign.toml: {err}"))
        })?;
        check_source_size_with_limit(
            manifest_toml.len(),
            limits.max_source_bytes,
            "MAX_SOURCE_BYTES",
        )?;
        guard.push(budget.try_reserve(manifest_toml.capacity())?);
        writes.push(PlannedFileWrite {
            rel_path: "akdesign.toml".to_owned(),
            contents: manifest_toml.into_bytes(),
            precondition: precondition_for("akdesign.toml", existing_digests),
            stream_source: None,
        });
    }

    if let Some((sidecar_bytes, sidecar_reservation)) =
        serialize_sync_back_fig_envelope_sidecar(edited_doc, project, budget)?
    {
        let sidecar_rel = "preservation/fig-envelope.json";
        let precondition = if project.preservation.is_some() {
            require_existing_precondition(sidecar_rel, existing_digests)?
        } else {
            precondition_for(sidecar_rel, existing_digests)
        };
        guard.push(sidecar_reservation);
        writes.push(PlannedFileWrite {
            rel_path: sidecar_rel.to_owned(),
            contents: sidecar_bytes,
            precondition,
            stream_source: None,
        });
    }

    if let Some(store) = incoming_assets {
        let preserved_ref = edited_doc
            .preserved
            .as_deref()
            .or(project.preservation.as_deref());
        let mut planned_assets = SeenAssets::default();
        for asset in resolve_store_assets(store, preserved_ref, budget) {
            let asset = asset?;
            if asset.is_stored_in(&project.assets) {
                continue;
            }
            if let Some(existing) = existing_digests.get(&asset.rel_path) {
                if asset.matches_digest(&existing.sha256) {
                    continue;
                }
                return Err(DesignError::Validation(format!(
                    "incoming asset `{}` conflicts with existing file digest `{}`",
                    asset.rel_path, existing.sha256
                )));
            }
            if planned_assets.is_duplicate(&asset, "conflicting incoming assets map to")? {
                continue;
            }
            writes.push(asset.into_planned_write(
                FilePrecondition::Absent,
                limits,
                budget,
                &mut guard,
            )?);
        }
    }

    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    deletes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(BudgetedEditPlan {
        plan: EditPlan {
            description: format!(
                "sync back edits into split project `{}`",
                project.manifest.name
            ),
            writes,
            deletes,
        },
        guard,
        diagnostics,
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

fn module_unchanged(original: &ParsedModule, updated: &ParsedModule) -> bool {
    if original == updated {
        return true;
    }
    let ParsedModule {
        kind,
        rel_path,
        uses,
        slots,
        slot_fills,
        document: orig_doc,
        spans,
        preservation_ref,
        made_ids,
    } = original;
    if *kind != updated.kind
        || *rel_path != updated.rel_path
        || *uses != updated.uses
        || *slots != updated.slots
        || *slot_fills != updated.slot_fills
        || *spans != updated.spans
        || *preservation_ref != updated.preservation_ref
        || *made_ids != updated.made_ids
    {
        return false;
    }
    let AkDesignDocument {
        name,
        version,
        color_profile,
        pages: orig_pages,
        nodes,
        collections,
        styles,
        code_connect,
        preserved,
        provenance,
    } = orig_doc;
    let upd_doc = &updated.document;
    if *name != upd_doc.name
        || *version != upd_doc.version
        || *color_profile != upd_doc.color_profile
        || *nodes != upd_doc.nodes
        || *collections != upd_doc.collections
        || *styles != upd_doc.styles
        || *code_connect != upd_doc.code_connect
        || *preserved != upd_doc.preserved
        || *provenance != upd_doc.provenance
    {
        return false;
    }
    match updated.kind {
        ModuleKind::Screen | ModuleKind::Component => {
            upd_doc.pages.is_empty()
                && orig_pages
                    .iter()
                    .all(|page| is_synthetic_default_page(original, page))
        }
        ModuleKind::Page => {
            let orig_only_own_roots = orig_pages.iter().all(|page| {
                page.root_children
                    .iter()
                    .all(|id| orig_doc.nodes.contains_key(id))
            });
            if !orig_only_own_roots || orig_pages.len() != upd_doc.pages.len() {
                return false;
            }
            orig_pages
                .iter()
                .zip(&upd_doc.pages)
                .all(|(orig_p, upd_p)| {
                    orig_p.id == upd_p.id
                        && orig_p.name == upd_p.name
                        && orig_p.background == upd_p.background
                        && orig_p.background_token == upd_p.background_token
                        && orig_p.root_children.iter().eq(upd_p
                            .root_children
                            .iter()
                            .filter(|id| upd_doc.nodes.contains_key(*id)))
                })
        }
        _ => false,
    }
}

/// Only the list in the manifest puts a master with a file of its own on a page.
fn has_component_root(
    module: &ParsedModule,
    page: &PageMeta,
    modules: &BTreeMap<String, ParsedModule>,
) -> bool {
    let roots: BTreeSet<&NodeId> = page.root_children.iter().collect();
    let used = module.uses.iter();
    used.filter_map(|decl| modules.get(&decl.module_path))
        .filter(|used| used.kind == ModuleKind::Component)
        .any(|used| used.document.nodes.keys().any(|id| roots.contains(id)))
}

pub(super) fn any_page_needs_root_order(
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
        if has_component_root(module, page, updated_modules) {
            return true;
        }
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

pub(super) fn validate_token_ref_in_modules(
    raw_ref: &str,
    module_path: &str,
    modules: &BTreeMap<String, ParsedModule>,
    alias_tables: &BTreeMap<&str, BTreeMap<&str, &str>>,
) -> DesignResult<()> {
    let shown = shown_ref(raw_ref);
    let (had_sigil, body) = match ref_base(raw_ref).strip_prefix('$') {
        Some(s) => (true, s),
        None => (false, ref_base(raw_ref)),
    };
    if body.is_empty() {
        return Err(DesignError::Validation(format!(
            "dangling token reference `{shown}` in `{module_path}`: empty token reference"
        )));
    }
    if let Some((prefix, rest)) = body.split_once('.') {
        if rest.is_empty() {
            return Err(DesignError::Validation(format!(
                "dangling token reference `{shown}` in `{module_path}`: empty token name"
            )));
        }
        if let Some(&target_path) = alias_tables.get(module_path).and_then(|m| m.get(prefix)) {
            let mut visited = BTreeSet::new();
            if find_token_in_module(target_path, rest, modules, &mut visited)?.is_some() {
                return Ok(());
            }
            return Err(DesignError::Validation(format!(
                "dangling token reference `{shown}` in `{module_path}`: `{rest}` not found in `{target_path}`"
            )));
        }
        if !had_sigil {
            let mut visited = BTreeSet::new();
            if find_token_in_module(module_path, body, modules, &mut visited)?.is_some() {
                return Ok(());
            }
        }
        return Err(DesignError::Validation(format!(
            "dangling token reference `{shown}` in `{module_path}`: unknown import alias `{prefix}`"
        )));
    }

    if !had_sigil {
        let mut visited = BTreeSet::new();
        if find_token_in_module(module_path, body, modules, &mut visited)?.is_some() {
            return Ok(());
        }
    }
    Err(DesignError::Validation(format!(
        "dangling token reference `{shown}` in `{module_path}`: expected `$alias.token`"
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
        if let Some(var_part) = strip_collection_prefix(rest, col_key.as_str()) {
            prefix_candidates.push((col_key.len(), col_key.as_str(), col, var_part));
        }
        if col.name != *col_key
            && let Some(var_part) = strip_collection_prefix(rest, col.name.as_str())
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

pub(super) fn validate_style_ref_in_modules(
    raw_ref: &str,
    module_path: &str,
    modules: &BTreeMap<String, ParsedModule>,
    alias_tables: &BTreeMap<&str, BTreeMap<&str, &str>>,
) -> DesignResult<()> {
    let (had_sigil, body) = match raw_ref.strip_prefix('@') {
        Some(s) => (true, s),
        None => (false, ref_base(raw_ref)),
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
