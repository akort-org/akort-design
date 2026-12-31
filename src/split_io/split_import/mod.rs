use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, EditPlan, ModuleKind, NodeId, PageMeta, ParsedModule,
    ProjectLimitsConfig, ProjectManifest,
};
use crate::limits::{DesignLimits, RequestMemoryBudget, ReservationHandle};
use crate::linker::scope::{doc_has_scoped_ids, localize_modules};
use crate::linker::single_file_sidecar_path;
use crate::source_path::{SOURCE_EXT, is_source_path};
use crate::split_io::envelope::serialize_fig_envelope_sidecar_remapped;
use crate::split_io::{
    TOKENS_MODULE, UniqueSourceIndex, check_source_size_with_limit, disambiguate_filename,
    serialize_fig_envelope_sidecar,
};
use crate::traits::DesignFormatter;

mod assets_promote;
mod component_places;
mod partition;
mod uses;

use assets_promote::{PlannedWrites, build_auto_manifest_limits, module_emitted_ast_depth};
use partition::{
    collect_subtree_ids, discover_traversal_order, map_nodes_to_pages, validate_file_stem,
};

use uses::wire_module_uses;

pub(crate) use assets_promote::{
    SeenAssets, apply_promoted_components, child_order_around, is_streamed_asset_path,
    resolve_store_assets,
};
pub(crate) use component_places::ComponentPlaces;
pub(crate) use partition::{is_top_level_on_page, validate_document_budgets_with_limits};
pub(crate) use uses::{
    SYMBOL_ONLY_PAGE_ALIAS_PREFIX, aliases_place_masters, build_component_name_index,
    disambiguate_alias, merge_page_uses_preserving_ownership, merge_uses_preserving_aliases,
    page_uses_need_alias_update, resolve_component_target_module,
};

const SINGLE_FILE_SIZE_LIMIT_LABEL: &str =
    "MAX_SOURCE_BYTES (use split-directory mode: akort-design import <in.fig> -o <dir/>)";

/// An edit plan with the budget charges for the bytes its `writes` own.
#[derive(Debug, Clone)]
pub struct BudgetedEditPlan {
    pub plan: EditPlan,
    pub guard: ReservationHandle,
    /// What the plan could not keep.
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

/// `stem` may end in `.akd` or `.akd`, which then names the source; without one it becomes `.akd`.
pub fn plan_single_file_import(
    stem: &str,
    doc: &AkDesignDocument,
    assets: &crate::ir::AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    plan_single_file_import_with_limits(
        stem,
        doc,
        assets,
        existing_digests,
        formatter,
        &DesignLimits::default(),
    )
}

pub fn plan_single_file_import_with_limits(
    stem: &str,
    doc: &AkDesignDocument,
    assets: &crate::ir::AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    limits: &DesignLimits,
) -> DesignResult<EditPlan> {
    let budget = RequestMemoryBudget::new(limits.clamped_to_hard_ceilings().max_peak_request_bytes);
    plan_single_file_import_with_budget(
        stem,
        doc,
        assets,
        existing_digests,
        formatter,
        limits,
        &budget,
    )
    .map(|budgeted| budgeted.plan)
}

pub fn plan_single_file_import_with_budget(
    stem: &str,
    doc: &AkDesignDocument,
    assets: &crate::ir::AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<BudgetedEditPlan> {
    let clamped = limits.clamped_to_hard_ceilings();
    let limits = &clamped;
    validate_file_stem(stem)?;
    let source = if is_source_path(stem) {
        stem.to_owned()
    } else {
        format!("{stem}{SOURCE_EXT}")
    };
    let _summary = validate_document_budgets_with_limits(doc, limits)?;

    let localized = if doc_has_scoped_ids(doc) {
        let mut single = BTreeMap::from([(
            source.clone(),
            ParsedModule {
                kind: ModuleKind::SingleFile,
                rel_path: source.clone(),
                document: doc.clone(),
                ..ParsedModule::default()
            },
        )]);
        let report = localize_modules(&mut single);
        let localized_doc = single
            .remove(&source)
            .map(|module| module.document)
            .ok_or_else(|| {
                DesignError::Validation("missing localized single-file module".to_owned())
            })?;
        let id_remap = report.old_to_new_ids();
        let diagnostics = report.to_diagnostics();
        Some((localized_doc, id_remap, diagnostics))
    } else {
        None
    };

    let effective_doc = localized.as_ref().map_or(doc, |(d, _, _)| d);
    let formatted = formatter.format(effective_doc);
    check_source_size_with_limit(
        formatted.len(),
        limits.max_source_bytes,
        SINGLE_FILE_SIZE_LIMIT_LABEL,
    )?;

    let mut planned = PlannedWrites::new(existing_digests, limits, budget);
    planned.push_planned_write(source.clone(), formatted.into_bytes())?;
    let envelope = single_file_sidecar_path(&source);
    // Without an envelope of its own the source would take up that of its twin.
    planned.ensure_free_of_twin(&envelope)?;

    if let Some(preserved) = doc.preserved.as_deref() {
        let (sidecar_bytes, sidecar_reservation) = match &localized {
            Some((localized_doc, id_remap, _)) => {
                serialize_fig_envelope_sidecar_remapped(preserved, localized_doc, id_remap, budget)?
            }
            None => serialize_fig_envelope_sidecar(preserved, doc, budget)?,
        };
        planned.push_reserved_write(envelope, sidecar_bytes, sidecar_reservation)?;
    }

    planned.append_asset_writes(assets, doc.preserved.as_deref())?;
    let PlannedWrites {
        mut writes, guard, ..
    } = planned;
    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let diagnostics = localized.map_or_else(Vec::new, |(_, _, diags)| diags);

    Ok(BudgetedEditPlan {
        plan: EditPlan {
            description: format!("single-file import `{source}`"),
            writes,
            deletes: Vec::new(),
        },
        guard,
        diagnostics,
    })
}

pub fn split_import(
    doc: &AkDesignDocument,
    assets: &crate::ir::AssetStore,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    split_import_with_digests(doc, assets, &BTreeMap::new(), formatter)
}

pub fn split_import_with_digests(
    doc: &AkDesignDocument,
    assets: &crate::ir::AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    split_import_with_limits(
        doc,
        assets,
        existing_digests,
        formatter,
        &DesignLimits::default(),
    )
}

pub fn split_import_with_limits(
    doc: &AkDesignDocument,
    assets: &crate::ir::AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    limits: &DesignLimits,
) -> DesignResult<EditPlan> {
    let budget = RequestMemoryBudget::new(limits.clamped_to_hard_ceilings().max_peak_request_bytes);
    split_import_with_budget(doc, assets, existing_digests, formatter, limits, &budget)
        .map(|budgeted| budgeted.plan)
}

pub fn split_import_with_budget(
    doc: &AkDesignDocument,
    assets: &crate::ir::AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<BudgetedEditPlan> {
    let clamped = limits.clamped_to_hard_ceilings();
    let limits = &clamped;
    let budget_summary = validate_document_budgets_with_limits(doc, limits)?;
    let max_ast_depth = limits.max_ast_depth;

    let preservation_ref = doc
        .preserved
        .is_some()
        .then(|| "preservation/fig-envelope.json".to_owned());
    let has_tokens = !doc.collections.is_empty() || !doc.styles.is_empty();

    let mut modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    if has_tokens {
        let tokens_path = TOKENS_MODULE.to_owned();
        let mut module = new_parsed_module(
            ModuleKind::Token,
            tokens_path.clone(),
            doc,
            preservation_ref.as_deref(),
        );
        module.document.collections = doc.collections.clone();
        module.document.styles = doc.styles.clone();
        modules.insert(tokens_path, module);
    }

    let places = ComponentPlaces::new(doc, max_ast_depth);
    let ordered_node_ids = discover_traversal_order(doc, max_ast_depth)?;
    let mut component_roots = Vec::new();
    let mut artboard_roots = Vec::new();
    let mut promoted_section_components: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for node_id in &ordered_node_ids {
        let Some(node) = doc.nodes.get(node_id) else {
            continue;
        };
        if !places.has_extracted_component_above(node_id)? && places.should_extract(node_id)? {
            if !is_top_level_on_page(doc, node_id)
                && let Some(parent_id) = &node.parent
                && doc.nodes.contains_key(parent_id)
            {
                promoted_section_components.insert(node_id.clone(), parent_id.clone());
            }
            component_roots.push(node_id.clone());
        } else if !places.has_extracted_above(node_id)?
            && node.is_artboard
            && is_top_level_on_page(doc, node_id)
        {
            artboard_roots.push(node_id.clone());
        }
    }

    let mut state = SplitBuildState {
        modules,
        claimed: BTreeSet::new(),
        node_to_module: BTreeMap::new(),
        source_to_module: UniqueSourceIndex::default(),
    };
    extract_root_modules(
        &mut state,
        doc,
        component_roots,
        ModuleKind::Component,
        "components",
        preservation_ref.as_deref(),
        max_ast_depth,
    )?;
    extract_root_modules(
        &mut state,
        doc,
        artboard_roots,
        ModuleKind::Screen,
        "screens",
        preservation_ref.as_deref(),
        max_ast_depth,
    )?;
    let SplitBuildState {
        mut modules,
        claimed,
        mut node_to_module,
        mut source_to_module,
    } = state;

    let mut used_page_names: BTreeSet<String> = BTreeSet::new();
    let mut page_paths: Vec<String> = Vec::with_capacity(doc.pages.len());
    let mut page_id_to_path: BTreeMap<NodeId, String> = BTreeMap::new();
    for (idx, page) in doc.pages.iter().enumerate() {
        let fallback_name = format!("page-{}", idx + 1);
        let label = if page.name.trim().is_empty() {
            fallback_name.as_str()
        } else {
            page.name.as_str()
        };
        let kebab = disambiguate_filename(label, &mut used_page_names);
        let rel_path = format!("pages/{kebab}{SOURCE_EXT}");
        page_paths.push(rel_path.clone());
        page_id_to_path.insert(page.id.clone(), rel_path.clone());
        let mut module = new_parsed_module(
            ModuleKind::Page,
            rel_path.clone(),
            doc,
            preservation_ref.as_deref(),
        );
        module.document.pages = vec![page.clone()];
        modules.insert(rel_path, module);
    }

    let node_to_page_path = map_nodes_to_pages(doc, &page_paths, &page_id_to_path, max_ast_depth)?;
    let unclaimed_ids: Vec<NodeId> = doc
        .nodes
        .keys()
        .filter(|id| !claimed.contains(*id))
        .cloned()
        .collect();

    if !unclaimed_ids.is_empty() && page_paths.is_empty() {
        let fallback_path = format!("pages/main{SOURCE_EXT}");
        let fallback_page = PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: unclaimed_ids
                .iter()
                .filter(|id| doc.nodes.get(*id).is_some_and(|n| n.parent.is_none()))
                .cloned()
                .collect(),
        };
        page_paths.push(fallback_path.clone());
        let mut module = new_parsed_module(
            ModuleKind::Page,
            fallback_path.clone(),
            doc,
            preservation_ref.as_deref(),
        );
        module.document.pages = vec![fallback_page];
        modules.insert(fallback_path, module);
    }

    let default_page_path = page_paths.first().cloned();
    for id in unclaimed_ids {
        let Some(node) = doc.nodes.get(&id) else {
            continue;
        };
        let target_path = node_to_page_path
            .get(&id)
            .cloned()
            .or_else(|| default_page_path.clone());
        if let Some(page_path) = target_path
            && let Some(page_mod) = modules.get_mut(&page_path)
        {
            node_to_module.insert(id.clone(), page_path.clone());
            if let Some(sid) = &node.source_id {
                source_to_module.insert(sid.as_str().to_owned(), page_path);
            }
            page_mod.document.nodes.insert(id, node.clone());
        }
    }

    apply_promoted_components(
        doc,
        &promoted_section_components,
        &mut modules,
        &mut node_to_module,
        &mut source_to_module,
    );

    let emitted_node_count: usize = modules
        .values()
        .map(|module| module.document.nodes.len())
        .fold(0usize, usize::saturating_add);
    if emitted_node_count > limits.max_nodes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: emitted_node_count as u64,
            max: limits.max_nodes as u64,
        });
    }

    for (key, entry) in &doc.code_connect {
        let target_path = node_to_module
            .get(&NodeId::new(entry.node_id.clone()))
            .or_else(|| source_to_module.get(&entry.node_id))
            .or_else(|| node_to_module.get(&NodeId::new(key.clone())))
            .or_else(|| source_to_module.get(key))
            .cloned()
            .or_else(|| default_page_path.clone())
            .or_else(|| modules.keys().next().cloned());
        if let Some(path) = target_path
            && let Some(module) = modules.get_mut(&path)
        {
            module
                .document
                .code_connect
                .insert(key.clone(), entry.clone());
        }
    }

    wire_module_uses(&mut modules, &node_to_module, &source_to_module, has_tokens);

    let raw_page_root_order: BTreeMap<String, Vec<String>> = modules
        .iter()
        .filter_map(|(rel_path, module)| {
            if module.kind == ModuleKind::Page
                && let Some(page) = module.document.pages.first()
                && !page.root_children.is_empty()
            {
                Some((
                    rel_path.clone(),
                    page.root_children
                        .iter()
                        .map(|id| id.as_str().to_owned())
                        .collect(),
                ))
            } else {
                None
            }
        })
        .collect();
    let raw_child_order = child_order_around(doc, &promoted_section_components);
    let localize_report = localize_modules(&mut modules);
    let page_root_order: BTreeMap<String, Vec<String>> = raw_page_root_order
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
    let diagnostics = localize_report.to_diagnostics();

    let planned_min_files = 1usize
        .saturating_add(modules.len())
        .saturating_add(usize::from(doc.preserved.is_some()));
    if planned_min_files > limits.max_project_files {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: planned_min_files as u64,
            max: limits.max_project_files as u64,
        });
    }

    let mut planned = PlannedWrites::new(existing_digests, limits, budget);
    let mut manifest = ProjectManifest {
        name: if doc.name.trim().is_empty() {
            "untitled".to_owned()
        } else {
            doc.name.clone()
        },
        color_profile: Some(doc.color_profile),
        pages: page_paths.clone(),
        page_root_order,
        child_order,
        ..Default::default()
    };
    let manifest_toml = toml::to_string_pretty(&manifest)
        .map_err(|err| DesignError::Codec(format!("failed to serialize akdesign.toml: {err}")))?;
    check_source_size_with_limit(
        manifest_toml.len(),
        limits.max_source_bytes,
        "MAX_SOURCE_BYTES",
    )?;
    let base_manifest_len = manifest_toml.len();
    let manifest_idx = planned.writes.len();
    let mut manifest_reservation = budget.try_reserve(manifest_toml.capacity())?;
    planned.push_uncharged_write("akdesign.toml".to_owned(), manifest_toml.into_bytes())?;

    let mut max_source_bytes = 0usize;
    for (rel_path, module) in &modules {
        let formatted = formatter.format_module(module)?;
        check_source_size_with_limit(formatted.len(), limits.max_source_bytes, "MAX_SOURCE_BYTES")?;
        max_source_bytes = max_source_bytes.max(formatted.len());
        planned.push_planned_write(rel_path.clone(), formatted.into_bytes())?;
    }

    if let Some(preserved) = doc.preserved.as_deref() {
        let (sidecar_bytes, sidecar_reservation) =
            serialize_fig_envelope_sidecar(preserved, doc, budget)?;
        planned.push_reserved_write(
            "preservation/fig-envelope.json".to_owned(),
            sidecar_bytes,
            sidecar_reservation,
        )?;
    }

    planned.append_asset_writes(assets, doc.preserved.as_deref())?;
    let PlannedWrites {
        mut writes,
        mut guard,
        total_files,
        total_bytes,
        ..
    } = planned;

    let max_emitted_ast_depth = modules
        .values()
        .map(module_emitted_ast_depth)
        .max()
        .unwrap_or(0)
        .max(budget_summary.max_ast_depth);

    if let Some(mut limits_cfg) = build_auto_manifest_limits(
        doc.nodes.len(),
        emitted_node_count,
        budget_summary.artboard_count,
        max_emitted_ast_depth,
        max_source_bytes,
        base_manifest_len,
        total_files,
        total_bytes,
        limits,
    ) {
        let mut final_manifest_toml = String::new();
        for _ in 0..3 {
            manifest.limits = Some(limits_cfg.clone());
            let candidate_toml = toml::to_string_pretty(&manifest).map_err(|err| {
                DesignError::Codec(format!("failed to serialize akdesign.toml: {err}"))
            })?;
            let candidate_total_bytes = total_bytes
                .saturating_sub(base_manifest_len)
                .saturating_add(candidate_toml.len());
            let recomputed = build_auto_manifest_limits(
                doc.nodes.len(),
                emitted_node_count,
                budget_summary.artboard_count,
                max_emitted_ast_depth,
                max_source_bytes,
                candidate_toml.len(),
                total_files,
                candidate_total_bytes,
                limits,
            );
            final_manifest_toml = candidate_toml;
            match recomputed {
                Some(next_cfg) if next_cfg != limits_cfg => limits_cfg = next_cfg,
                _ => break,
            }
        }
        check_source_size_with_limit(
            final_manifest_toml.len(),
            limits.max_source_bytes,
            "MAX_SOURCE_BYTES",
        )?;
        let updated_total_bytes = total_bytes
            .saturating_sub(base_manifest_len)
            .saturating_add(final_manifest_toml.len());
        if updated_total_bytes > limits.max_project_total_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: updated_total_bytes as u64,
                max: limits.max_project_total_bytes as u64,
            });
        }
        let final_reservation = budget.try_reserve(final_manifest_toml.capacity())?;
        writes[manifest_idx].contents = final_manifest_toml.into_bytes();
        manifest_reservation = final_reservation;
    }
    guard.push(manifest_reservation);

    let manifest_limits = manifest
        .limits
        .as_ref()
        .map(ProjectLimitsConfig::to_validated_limits)
        .transpose()?;
    let effective_reload_limits =
        DesignLimits::resolve_with_manifest(limits, true, manifest_limits.as_ref());
    if max_emitted_ast_depth > effective_reload_limits.max_ast_depth {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: max_emitted_ast_depth as u64,
            max: effective_reload_limits.max_ast_depth as u64,
        });
    }

    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(BudgetedEditPlan {
        plan: EditPlan {
            description: format!("split-directory import `{}`", manifest.name),
            writes,
            deletes: Vec::new(),
        },
        guard,
        diagnostics,
    })
}

struct SplitBuildState {
    modules: BTreeMap<String, ParsedModule>,
    claimed: BTreeSet<NodeId>,
    node_to_module: BTreeMap<NodeId, String>,
    source_to_module: UniqueSourceIndex,
}

fn extract_root_modules(
    state: &mut SplitBuildState,
    doc: &AkDesignDocument,
    roots: Vec<NodeId>,
    kind: ModuleKind,
    dir: &str,
    preservation_ref: Option<&str>,
    max_ast_depth: usize,
) -> DesignResult<()> {
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for root_id in roots {
        if state.claimed.contains(&root_id) {
            continue;
        }
        let Some(root_node) = doc.nodes.get(&root_id) else {
            continue;
        };
        let label = if root_node.name.trim().is_empty() {
            root_node.id.as_str()
        } else {
            root_node.name.as_str()
        };
        let kebab = disambiguate_filename(label, &mut used_names);
        let rel_path = format!("{dir}/{kebab}{SOURCE_EXT}");
        let subtree_ids = collect_subtree_ids(doc, &root_id, &state.claimed, max_ast_depth)?;
        let mut mod_nodes = BTreeMap::new();
        for id in subtree_ids {
            if let Some(node) = doc.nodes.get(&id) {
                state.claimed.insert(id.clone());
                state.node_to_module.insert(id.clone(), rel_path.clone());
                if let Some(sid) = &node.source_id {
                    state
                        .source_to_module
                        .insert(sid.as_str().to_owned(), rel_path.clone());
                }
                let mut cloned = node.clone();
                if id == root_id {
                    cloned.parent = None;
                }
                mod_nodes.insert(id, cloned);
            }
        }
        let mut module = new_parsed_module(kind, rel_path.clone(), doc, preservation_ref);
        module.document.nodes = mod_nodes;
        state.modules.insert(rel_path, module);
    }
    Ok(())
}

fn new_parsed_module(
    kind: ModuleKind,
    rel_path: String,
    source_doc: &AkDesignDocument,
    preservation_ref: Option<&str>,
) -> ParsedModule {
    ParsedModule {
        kind,
        rel_path,
        uses: Vec::new(),
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: AkDesignDocument {
            name: source_doc.name.clone(),
            version: source_doc.version,
            color_profile: source_doc.color_profile,
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref: preservation_ref.map(ToOwned::to_owned),
        made_ids: Vec::new(),
    }
}
