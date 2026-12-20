use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, EditPlan, ModuleKind, NodeId, NodeKind,
    NodeRecord, OverrideValue, PageMeta, Paint, PaintKind, ParsedModule, PlannedFileWrite,
    PreservedFigData, ProjectManifest, SourceId, Transform2D, UseDecl,
};
use crate::limits::{
    MAX_ARTBOARDS, MAX_AST_DEPTH, MAX_IMAGE_ENCODED_BYTES, MAX_NODES, MAX_PROJECT_FILES,
    MAX_PROJECT_TOTAL_BYTES,
};
use crate::split_io::{
    check_source_size, disambiguate_filename, disambiguate_source_id, module_alias_from_path,
    node_uses_tokens_or_styles, precondition_for, serialize_fig_envelope_sidecar,
};
use crate::traits::DesignFormatter;

const SINGLE_FILE_SIZE_LIMIT_LABEL: &str =
    "MAX_SOURCE_BYTES (use split-directory mode: akort-design import <in.fig> -o <dir/>)";

pub fn plan_single_file_import(
    stem: &str,
    doc: &AkDesignDocument,
    assets: &AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    validate_file_stem(stem)?;
    validate_document_budgets(doc)?;

    let formatted = formatter.format(doc);
    check_source_size(formatted.len(), SINGLE_FILE_SIZE_LIMIT_LABEL)?;

    let mut writes = Vec::new();
    let mut total_files = 0usize;
    let mut total_bytes = 0usize;
    let main_rel = format!("{stem}.akdesign");
    push_planned_write(
        &mut writes,
        &mut total_files,
        &mut total_bytes,
        existing_digests,
        main_rel,
        formatted.into_bytes(),
    )?;

    if let Some(preserved) = &doc.preserved {
        let sidecar_rel = format!("{stem}.akdesign.fig-envelope.json");
        let sidecar_bytes = serialize_fig_envelope_sidecar(preserved, doc)?;
        push_planned_write(
            &mut writes,
            &mut total_files,
            &mut total_bytes,
            existing_digests,
            sidecar_rel,
            sidecar_bytes,
        )?;
    }

    append_asset_writes(
        assets,
        doc.preserved.as_ref(),
        existing_digests,
        &mut writes,
        &mut total_files,
        &mut total_bytes,
    )?;
    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(EditPlan {
        description: format!("single-file import `{stem}.akdesign`"),
        writes,
        deletes: Vec::new(),
    })
}

pub fn split_import(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    split_import_with_digests(doc, assets, &BTreeMap::new(), formatter)
}

pub fn split_import_with_digests(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    validate_document_budgets(doc)?;

    let preservation_ref = doc
        .preserved
        .is_some()
        .then(|| "preservation/fig-envelope.json".to_owned());
    let has_tokens = !doc.collections.is_empty() || !doc.styles.is_empty();

    let mut modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    if has_tokens {
        let tokens_path = "tokens/tokens.akdesign".to_owned();
        modules.insert(
            tokens_path.clone(),
            ParsedModule {
                kind: ModuleKind::Token,
                rel_path: tokens_path,
                uses: Vec::new(),
                slots: BTreeMap::new(),
                slot_fills: BTreeMap::new(),
                document: AkDesignDocument {
                    name: doc.name.clone(),
                    version: doc.version,
                    color_profile: doc.color_profile,
                    collections: doc.collections.clone(),
                    styles: doc.styles.clone(),
                    ..Default::default()
                },
                spans: BTreeMap::new(),
                preservation_ref: preservation_ref.clone(),
            },
        );
    }

    let ordered_node_ids = discover_traversal_order(doc)?;
    let mut component_roots = Vec::new();
    let mut artboard_roots = Vec::new();
    let mut promoted_section_components: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for node_id in &ordered_node_ids {
        let Some(node) = doc.nodes.get(node_id) else {
            continue;
        };
        if !has_extracted_component_ancestor_checked(doc, node_id)?
            && should_extract_component_checked(doc, node_id)?
        {
            if !is_top_level_on_page(doc, node_id)
                && let Some(parent_id) = &node.parent
                && doc.nodes.contains_key(parent_id)
            {
                promoted_section_components.insert(node_id.clone(), parent_id.clone());
            }
            component_roots.push(node_id.clone());
        } else if !has_extracted_ancestor_checked(doc, node_id)?
            && node.is_artboard
            && is_top_level_on_page(doc, node_id)
        {
            artboard_roots.push(node_id.clone());
        }
    }

    let mut claimed: BTreeSet<NodeId> = BTreeSet::new();
    let mut node_to_module: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut source_to_module: BTreeMap<String, String> = BTreeMap::new();

    let mut used_component_names: BTreeSet<String> = BTreeSet::new();
    for root_id in component_roots {
        if claimed.contains(&root_id) {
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
        let kebab = disambiguate_filename(label, &mut used_component_names);
        let rel_path = format!("components/{kebab}.akdesign");
        let subtree_ids = collect_subtree_ids(doc, &root_id, &claimed)?;
        let mut mod_nodes = BTreeMap::new();
        for id in subtree_ids {
            if let Some(node) = doc.nodes.get(&id) {
                claimed.insert(id.clone());
                node_to_module.insert(id.clone(), rel_path.clone());
                if let Some(sid) = &node.source_id {
                    source_to_module.insert(sid.as_str().to_owned(), rel_path.clone());
                }
                let mut cloned = node.clone();
                if id == root_id {
                    cloned.parent = None;
                }
                mod_nodes.insert(id, cloned);
            }
        }
        modules.insert(
            rel_path.clone(),
            ParsedModule {
                kind: ModuleKind::Component,
                rel_path,
                uses: Vec::new(),
                slots: BTreeMap::new(),
                slot_fills: BTreeMap::new(),
                document: AkDesignDocument {
                    name: doc.name.clone(),
                    version: doc.version,
                    color_profile: doc.color_profile,
                    nodes: mod_nodes,
                    ..Default::default()
                },
                spans: BTreeMap::new(),
                preservation_ref: preservation_ref.clone(),
            },
        );
    }

    let mut used_screen_names: BTreeSet<String> = BTreeSet::new();
    for root_id in artboard_roots {
        if claimed.contains(&root_id) {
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
        let kebab = disambiguate_filename(label, &mut used_screen_names);
        let rel_path = format!("screens/{kebab}.akdesign");
        let subtree_ids = collect_subtree_ids(doc, &root_id, &claimed)?;
        let mut mod_nodes = BTreeMap::new();
        for id in subtree_ids {
            if let Some(node) = doc.nodes.get(&id) {
                claimed.insert(id.clone());
                node_to_module.insert(id.clone(), rel_path.clone());
                if let Some(sid) = &node.source_id {
                    source_to_module.insert(sid.as_str().to_owned(), rel_path.clone());
                }
                let mut cloned = node.clone();
                if id == root_id {
                    cloned.parent = None;
                }
                mod_nodes.insert(id, cloned);
            }
        }
        modules.insert(
            rel_path.clone(),
            ParsedModule {
                kind: ModuleKind::Screen,
                rel_path,
                uses: Vec::new(),
                slots: BTreeMap::new(),
                slot_fills: BTreeMap::new(),
                document: AkDesignDocument {
                    name: doc.name.clone(),
                    version: doc.version,
                    color_profile: doc.color_profile,
                    nodes: mod_nodes,
                    ..Default::default()
                },
                spans: BTreeMap::new(),
                preservation_ref: preservation_ref.clone(),
            },
        );
    }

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
        let rel_path = format!("pages/{kebab}.akdesign");
        page_paths.push(rel_path.clone());
        page_id_to_path.insert(page.id.clone(), rel_path.clone());
        modules.insert(
            rel_path.clone(),
            ParsedModule {
                kind: ModuleKind::Page,
                rel_path,
                uses: Vec::new(),
                slots: BTreeMap::new(),
                slot_fills: BTreeMap::new(),
                document: AkDesignDocument {
                    name: doc.name.clone(),
                    version: doc.version,
                    color_profile: doc.color_profile,
                    pages: vec![page.clone()],
                    ..Default::default()
                },
                spans: BTreeMap::new(),
                preservation_ref: preservation_ref.clone(),
            },
        );
    }

    let node_to_page_path = map_nodes_to_pages(doc, &page_paths, &page_id_to_path)?;
    let unclaimed_ids: Vec<NodeId> = doc
        .nodes
        .keys()
        .filter(|id| !claimed.contains(*id))
        .cloned()
        .collect();

    if !unclaimed_ids.is_empty() && page_paths.is_empty() {
        let fallback_path = "pages/main.akdesign".to_owned();
        let fallback_page = PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: unclaimed_ids
                .iter()
                .filter(|id| doc.nodes.get(*id).is_some_and(|n| n.parent.is_none()))
                .cloned()
                .collect(),
        };
        page_paths.push(fallback_path.clone());
        modules.insert(
            fallback_path.clone(),
            ParsedModule {
                kind: ModuleKind::Page,
                rel_path: fallback_path,
                uses: Vec::new(),
                slots: BTreeMap::new(),
                slot_fills: BTreeMap::new(),
                document: AkDesignDocument {
                    name: doc.name.clone(),
                    version: doc.version,
                    color_profile: doc.color_profile,
                    pages: vec![fallback_page],
                    ..Default::default()
                },
                spans: BTreeMap::new(),
                preservation_ref: preservation_ref.clone(),
            },
        );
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
    if emitted_node_count > MAX_NODES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: emitted_node_count as u64,
            max: MAX_NODES as u64,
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

    let mut page_root_order: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (rel_path, module) in &modules {
        if module.kind == ModuleKind::Page
            && let Some(page) = module.document.pages.first()
            && !page.root_children.is_empty()
        {
            page_root_order.insert(
                rel_path.clone(),
                page.root_children
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect(),
            );
        }
    }

    let planned_min_files = 1usize
        .saturating_add(modules.len())
        .saturating_add(usize::from(doc.preserved.is_some()));
    if planned_min_files > MAX_PROJECT_FILES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: planned_min_files as u64,
            max: MAX_PROJECT_FILES as u64,
        });
    }

    let mut writes = Vec::new();
    let mut total_files = 0usize;
    let mut total_bytes = 0usize;
    let manifest = ProjectManifest {
        name: if doc.name.trim().is_empty() {
            "untitled".to_owned()
        } else {
            doc.name.clone()
        },
        color_profile: Some(doc.color_profile),
        pages: page_paths.clone(),
        page_root_order,
        ..Default::default()
    };
    let manifest_toml = toml::to_string_pretty(&manifest)
        .map_err(|err| DesignError::Codec(format!("failed to serialize akdesign.toml: {err}")))?;
    check_source_size(manifest_toml.len(), "MAX_SOURCE_BYTES")?;
    push_planned_write(
        &mut writes,
        &mut total_files,
        &mut total_bytes,
        existing_digests,
        "akdesign.toml".to_owned(),
        manifest_toml.into_bytes(),
    )?;

    for (rel_path, module) in &modules {
        let formatted = formatter.format_module(module)?;
        check_source_size(formatted.len(), "MAX_SOURCE_BYTES")?;
        push_planned_write(
            &mut writes,
            &mut total_files,
            &mut total_bytes,
            existing_digests,
            rel_path.clone(),
            formatted.into_bytes(),
        )?;
    }

    if let Some(preserved) = &doc.preserved {
        let sidecar_rel = "preservation/fig-envelope.json".to_owned();
        let sidecar_bytes = serialize_fig_envelope_sidecar(preserved, doc)?;
        push_planned_write(
            &mut writes,
            &mut total_files,
            &mut total_bytes,
            existing_digests,
            sidecar_rel,
            sidecar_bytes,
        )?;
    }

    append_asset_writes(
        assets,
        doc.preserved.as_ref(),
        existing_digests,
        &mut writes,
        &mut total_files,
        &mut total_bytes,
    )?;
    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(EditPlan {
        description: format!("split-directory import `{}`", manifest.name),
        writes,
        deletes: Vec::new(),
    })
}

fn max_ast_depth_error(actual: usize) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_AST_DEPTH",
        actual: actual as u64,
        max: MAX_AST_DEPTH as u64,
    }
}

fn validate_document_budgets(doc: &AkDesignDocument) -> DesignResult<()> {
    if doc.nodes.len() > MAX_NODES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: doc.nodes.len() as u64,
            max: MAX_NODES as u64,
        });
    }
    let artboard_count = doc.nodes.values().filter(|n| n.is_artboard).count();
    if artboard_count > MAX_ARTBOARDS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            actual: artboard_count as u64,
            max: MAX_ARTBOARDS as u64,
        });
    }

    let mut has_child_parent: BTreeSet<&NodeId> = BTreeSet::new();
    for node in doc.nodes.values() {
        for child_id in &node.children {
            has_child_parent.insert(child_id);
        }
    }

    let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
    let mut stack: Vec<(&NodeId, usize)> = Vec::new();
    for node_id in doc.nodes.keys() {
        if !has_child_parent.contains(node_id) {
            validate_children_depth(doc, node_id, &mut visited, &mut stack)?;
        }
    }
    for page in &doc.pages {
        for root_id in &page.root_children {
            if !visited.contains(root_id) {
                validate_children_depth(doc, root_id, &mut visited, &mut stack)?;
            }
        }
    }
    for node_id in doc.nodes.keys() {
        if !visited.contains(node_id) {
            validate_children_depth(doc, node_id, &mut visited, &mut stack)?;
        }
    }

    let mut parent_depth_memo: BTreeMap<&NodeId, usize> = BTreeMap::new();
    let mut chain: Vec<&NodeId> = Vec::new();
    let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
    for start_id in doc.nodes.keys() {
        if parent_depth_memo.contains_key(start_id) {
            continue;
        }
        chain.clear();
        seen.clear();
        let mut cursor = Some(start_id);
        let mut base_depth = 0usize;
        while let Some(cur) = cursor {
            if let Some(&known_depth) = parent_depth_memo.get(cur) {
                base_depth = known_depth.saturating_add(1);
                break;
            }
            if !seen.insert(cur) {
                break;
            }
            chain.push(cur);
            if chain.len() - 1 > MAX_AST_DEPTH {
                return Err(max_ast_depth_error(chain.len() - 1));
            }
            cursor = doc
                .nodes
                .get(cur)
                .and_then(|n| n.parent.as_ref())
                .filter(|&p| doc.nodes.contains_key(p));
        }
        for (offset, &node_id) in chain.iter().rev().enumerate() {
            let depth = base_depth.saturating_add(offset);
            if depth > MAX_AST_DEPTH {
                return Err(max_ast_depth_error(depth));
            }
            parent_depth_memo.insert(node_id, depth);
        }
    }

    Ok(())
}

fn validate_children_depth<'a>(
    doc: &'a AkDesignDocument,
    root_id: &'a NodeId,
    visited: &mut BTreeSet<&'a NodeId>,
    stack: &mut Vec<(&'a NodeId, usize)>,
) -> DesignResult<()> {
    stack.clear();
    stack.push((root_id, 0));
    while let Some((node_id, depth)) = stack.pop() {
        let Some(node) = doc.nodes.get(node_id) else {
            continue;
        };
        if depth > MAX_AST_DEPTH {
            return Err(max_ast_depth_error(depth));
        }
        if !visited.insert(node_id) {
            continue;
        }
        let next_depth = depth.saturating_add(1);
        for child_id in node.children.iter().rev() {
            stack.push((child_id, next_depth));
        }
    }
    Ok(())
}

fn record_project_output(
    total_files: &mut usize,
    total_bytes: &mut usize,
    byte_len: usize,
) -> DesignResult<()> {
    let next_files = total_files.saturating_add(1);
    if next_files > MAX_PROJECT_FILES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: next_files as u64,
            max: MAX_PROJECT_FILES as u64,
        });
    }
    let next_bytes = total_bytes.saturating_add(byte_len);
    if next_bytes > MAX_PROJECT_TOTAL_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: next_bytes as u64,
            max: MAX_PROJECT_TOTAL_BYTES as u64,
        });
    }
    *total_files = next_files;
    *total_bytes = next_bytes;
    Ok(())
}

fn push_planned_write(
    writes: &mut Vec<PlannedFileWrite>,
    total_files: &mut usize,
    total_bytes: &mut usize,
    existing_digests: &BTreeMap<String, FileDigest>,
    rel_path: String,
    contents: Vec<u8>,
) -> DesignResult<()> {
    record_project_output(total_files, total_bytes, contents.len())?;
    writes.push(PlannedFileWrite {
        precondition: precondition_for(&rel_path, existing_digests),
        rel_path,
        contents,
    });
    Ok(())
}

fn validate_file_stem(stem: &str) -> DesignResult<()> {
    let bytes = stem.as_bytes();
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if stem.is_empty()
        || stem == "."
        || stem == ".."
        || stem.contains('/')
        || stem.contains('\\')
        || stem.contains("..")
        || stem.contains('\0')
        || has_drive_prefix
    {
        return Err(DesignError::InvalidParams(format!(
            "invalid import file stem `{stem}`: must be a safe single filename stem"
        )));
    }
    Ok(())
}

pub(crate) fn is_top_level_on_page(doc: &AkDesignDocument, node_id: &NodeId) -> bool {
    match doc.nodes.get(node_id).and_then(|n| n.parent.as_ref()) {
        None => true,
        Some(parent_id) => match doc.nodes.get(parent_id) {
            None => true,
            Some(parent) => matches!(parent.kind, NodeKind::Canvas | NodeKind::Document),
        },
    }
}

fn is_instanced_outside_page_container_checked(
    doc: &AkDesignDocument,
    comp_root_id: &NodeId,
) -> DesignResult<bool> {
    let Some(comp_root) = doc.nodes.get(comp_root_id) else {
        return Ok(false);
    };
    let mut target_ids: BTreeSet<&NodeId> = BTreeSet::from([comp_root_id]);
    if comp_root.kind == NodeKind::ComponentSet {
        let mut stack: Vec<(&NodeId, usize)> =
            comp_root.children.iter().map(|id| (id, 1)).collect();
        let mut seen: BTreeSet<&NodeId> = BTreeSet::from([comp_root_id]);
        while let Some((desc_id, depth)) = stack.pop() {
            let Some(desc) = doc.nodes.get(desc_id) else {
                continue;
            };
            if depth > MAX_AST_DEPTH {
                return Err(max_ast_depth_error(depth));
            }
            if !seen.insert(desc_id) {
                continue;
            }
            if desc.kind == NodeKind::Component {
                target_ids.insert(desc_id);
            }
            let next_depth = depth.saturating_add(1);
            for child_id in &desc.children {
                stack.push((child_id, next_depth));
            }
        }
    }

    let mut target_keys: BTreeSet<&str> = BTreeSet::new();
    for &tid in &target_ids {
        target_keys.insert(tid.as_str());
        if let Some(node) = doc.nodes.get(tid) {
            if let Some(sid) = &node.source_id {
                target_keys.insert(sid.as_str());
            }
            if !node.name.is_empty() {
                target_keys.insert(node.name.as_str());
            }
        }
    }

    let mut comp_ancestors: BTreeSet<&NodeId> = BTreeSet::new();
    let mut owner_top_level_artboard: Option<&NodeId> = None;
    {
        let mut cur = comp_root.parent.as_ref();
        let mut depth = 0usize;
        while let Some(anc_id) = cur {
            if anc_id == comp_root_id || !comp_ancestors.insert(anc_id) {
                break;
            }
            let Some(anc) = doc.nodes.get(anc_id) else {
                break;
            };
            depth = depth.saturating_add(1);
            if depth > MAX_AST_DEPTH {
                return Err(max_ast_depth_error(depth));
            }
            if owner_top_level_artboard.is_none()
                && anc.is_artboard
                && is_top_level_on_page(doc, anc_id)
            {
                owner_top_level_artboard = Some(anc_id);
            }
            cur = anc.parent.as_ref();
        }
    }

    for (inst_id, inst) in &doc.nodes {
        if inst.kind != NodeKind::Instance {
            continue;
        }
        let Some(comp_ref) = &inst.component_id else {
            continue;
        };
        let raw = comp_ref.as_str();
        let matches_target = target_keys.contains(raw)
            || raw
                .split_once("::")
                .or_else(|| raw.split_once('.'))
                .is_some_and(|(_, sym)| target_keys.contains(sym));
        if !matches_target {
            continue;
        }

        let mut ancestors: Vec<&NodeId> = Vec::new();
        let mut visited: BTreeSet<&NodeId> = BTreeSet::from([inst_id]);
        let mut cur = inst.parent.as_ref();
        let mut depth = 0usize;
        let mut inside_self = false;
        while let Some(anc_id) = cur {
            if anc_id == comp_root_id {
                inside_self = true;
                break;
            }
            if !visited.insert(anc_id) {
                break;
            }
            let Some(anc) = doc.nodes.get(anc_id) else {
                break;
            };
            depth = depth.saturating_add(1);
            if depth > MAX_AST_DEPTH {
                return Err(max_ast_depth_error(depth));
            }
            ancestors.push(anc_id);
            cur = anc.parent.as_ref();
        }
        if inside_self {
            continue;
        }

        let external_container = if let Some(owner_artboard) = owner_top_level_artboard {
            !ancestors.contains(&owner_artboard)
                || ancestors.iter().any(|&anc_id| {
                    anc_id != owner_artboard
                        && doc.nodes.get(anc_id).is_some_and(|anc| {
                            matches!(anc.kind, NodeKind::Component | NodeKind::ComponentSet)
                                && !comp_ancestors.contains(&anc_id)
                        })
                })
        } else {
            ancestors.iter().any(|&anc_id| {
                doc.nodes.get(anc_id).is_some_and(|anc| {
                    (anc.is_artboard && is_top_level_on_page(doc, anc_id))
                        || matches!(anc.kind, NodeKind::Component | NodeKind::ComponentSet)
                })
            })
        };
        if external_container {
            return Ok(true);
        }
    }

    Ok(false)
}

pub(crate) fn should_extract_component(doc: &AkDesignDocument, node_id: &NodeId) -> bool {
    should_extract_component_checked(doc, node_id).unwrap_or(false)
}

fn should_extract_component_checked(
    doc: &AkDesignDocument,
    node_id: &NodeId,
) -> DesignResult<bool> {
    let Some(node) = doc.nodes.get(node_id) else {
        return Ok(false);
    };
    if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
        return Ok(false);
    }
    if is_top_level_on_page(doc, node_id) {
        return Ok(true);
    }
    is_instanced_outside_page_container_checked(doc, node_id)
}

pub(crate) fn is_canonical_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn resolve_canonical_asset_sha256(
    key: &str,
    bytes: &[u8],
    meta: Option<&AssetSnapshot>,
    preserved: Option<&PreservedFigData>,
) -> DesignResult<String> {
    if key.is_empty()
        || key.contains('/')
        || key.contains('\\')
        || key.contains("..")
        || key.contains('\0')
    {
        return Err(DesignError::Validation(format!(
            "unsafe asset hash `{key}` in AssetStore"
        )));
    }
    if let Some(mapped) = preserved.and_then(|p| p.asset_wire_to_sha256.get(key))
        && is_canonical_sha256(mapped)
    {
        return Ok(mapped.clone());
    }
    if let Some(snapshot) = meta
        && is_canonical_sha256(&snapshot.sha256)
    {
        return Ok(snapshot.sha256.clone());
    }
    if is_canonical_sha256(key) {
        return Ok(key.to_owned());
    }
    Ok(crate::linker::sha256_hex(bytes))
}

pub(crate) fn sanitized_asset_ext(meta: Option<&AssetSnapshot>) -> &str {
    let raw_ext = meta.map_or("bin", |m| m.ext.trim_start_matches('.'));
    if !raw_ext.is_empty()
        && raw_ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        raw_ext
    } else {
        "bin"
    }
}

fn append_asset_writes(
    assets: &AssetStore,
    preserved: Option<&PreservedFigData>,
    existing_digests: &BTreeMap<String, FileDigest>,
    writes: &mut Vec<PlannedFileWrite>,
    total_files: &mut usize,
    total_bytes: &mut usize,
) -> DesignResult<()> {
    let mut seen_paths: BTreeMap<String, &[u8]> = BTreeMap::new();
    for (key, bytes) in &assets.blobs {
        if bytes.len() > MAX_IMAGE_ENCODED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_ENCODED_BYTES",
                actual: bytes.len() as u64,
                max: MAX_IMAGE_ENCODED_BYTES as u64,
            });
        }
        let meta = assets.meta.get(key);
        let canonical_sha = resolve_canonical_asset_sha256(key, bytes, meta, preserved)?;
        let ext = sanitized_asset_ext(meta);
        let rel_path = format!("assets/{canonical_sha}.{ext}");
        if let Some(&prev) = seen_paths.get(&rel_path) {
            if prev != bytes.as_slice() {
                return Err(DesignError::Validation(format!(
                    "conflicting assets map to canonical path `{rel_path}`"
                )));
            }
            continue;
        }
        record_project_output(total_files, total_bytes, bytes.len())?;
        seen_paths.insert(rel_path.clone(), bytes.as_slice());
        writes.push(PlannedFileWrite {
            precondition: precondition_for(&rel_path, existing_digests),
            rel_path,
            contents: bytes.clone(),
        });
    }
    Ok(())
}

fn discover_traversal_order(doc: &AkDesignDocument) -> DesignResult<Vec<NodeId>> {
    let mut order = Vec::with_capacity(doc.nodes.len());
    let mut visited = BTreeSet::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            dfs_order_iterative(doc, root_id, &mut visited, &mut order)?;
        }
    }
    for id in doc.nodes.keys() {
        dfs_order_iterative(doc, id, &mut visited, &mut order)?;
    }
    Ok(order)
}

fn dfs_order_iterative(
    doc: &AkDesignDocument,
    root_id: &NodeId,
    visited: &mut BTreeSet<NodeId>,
    order: &mut Vec<NodeId>,
) -> DesignResult<()> {
    let mut stack: Vec<(&NodeId, usize)> = vec![(root_id, 0)];
    while let Some((node_id, depth)) = stack.pop() {
        let Some(node) = doc.nodes.get(node_id) else {
            continue;
        };
        if depth > MAX_AST_DEPTH {
            return Err(max_ast_depth_error(depth));
        }
        if !visited.insert(node_id.clone()) {
            continue;
        }
        order.push(node_id.clone());
        let next_depth = depth.saturating_add(1);
        for child_id in node.children.iter().rev() {
            stack.push((child_id, next_depth));
        }
    }
    Ok(())
}

fn has_matching_ancestor_checked(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    include_top_level_artboards: bool,
) -> DesignResult<bool> {
    let mut visited = BTreeSet::new();
    let mut current = doc.nodes.get(node_id).and_then(|n| n.parent.as_ref());
    let mut depth = 0usize;
    while let Some(parent_id) = current {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        let Some(parent_node) = doc.nodes.get(parent_id) else {
            break;
        };
        depth = depth.saturating_add(1);
        if depth > MAX_AST_DEPTH {
            return Err(max_ast_depth_error(depth));
        }
        if (include_top_level_artboards
            && parent_node.is_artboard
            && is_top_level_on_page(doc, parent_id))
            || should_extract_component_checked(doc, parent_id)?
        {
            return Ok(true);
        }
        current = parent_node.parent.as_ref();
    }
    Ok(false)
}

fn has_extracted_component_ancestor_checked(
    doc: &AkDesignDocument,
    node_id: &NodeId,
) -> DesignResult<bool> {
    has_matching_ancestor_checked(doc, node_id, false)
}

fn has_extracted_ancestor_checked(doc: &AkDesignDocument, node_id: &NodeId) -> DesignResult<bool> {
    has_matching_ancestor_checked(doc, node_id, true)
}

pub(crate) fn has_extracted_component_ancestor(doc: &AkDesignDocument, node_id: &NodeId) -> bool {
    has_extracted_component_ancestor_checked(doc, node_id).unwrap_or(false)
}

pub(crate) fn has_extracted_ancestor(doc: &AkDesignDocument, node_id: &NodeId) -> bool {
    has_extracted_ancestor_checked(doc, node_id).unwrap_or(false)
}

pub(crate) fn apply_promoted_components(
    doc: &AkDesignDocument,
    promoted_components: &BTreeMap<NodeId, NodeId>,
    modules: &mut BTreeMap<String, ParsedModule>,
    node_to_module: &mut BTreeMap<NodeId, String>,
    source_to_module: &mut BTreeMap<String, String>,
) {
    if promoted_components.is_empty() {
        return;
    }
    let mut listed_roots: BTreeSet<NodeId> = modules
        .values()
        .flat_map(|m| m.document.pages.iter())
        .flat_map(|p| p.root_children.iter().cloned())
        .collect();
    let mut used_ids: BTreeSet<String> = doc
        .nodes
        .iter()
        .flat_map(|(id, n)| {
            std::iter::once(id.as_str().to_owned())
                .chain(n.source_id.as_ref().map(|s| s.as_str().to_owned()))
        })
        .collect();
    for m in modules.values() {
        for (id, n) in &m.document.nodes {
            used_ids.insert(id.as_str().to_owned());
            if let Some(sid) = &n.source_id {
                used_ids.insert(sid.as_str().to_owned());
            }
        }
        for p in &m.document.pages {
            used_ids.insert(p.id.as_str().to_owned());
        }
    }

    for (comp_id, former_parent_id) in promoted_components {
        let Some(parent_mod_path) = node_to_module.get(former_parent_id).cloned() else {
            continue;
        };
        let parent_kind = modules.get(&parent_mod_path).map(|m| m.kind);
        match parent_kind {
            Some(ModuleKind::Screen) => {
                let Some(orig_comp) = doc.nodes.get(comp_id) else {
                    continue;
                };
                let base = orig_comp
                    .source_id
                    .as_ref()
                    .map(SourceId::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        (!orig_comp.id.as_str().is_empty()).then_some(orig_comp.id.as_str())
                    })
                    .unwrap_or(orig_comp.name.as_str());
                let inst_source_id =
                    disambiguate_source_id(&format!("{base}.instance"), &mut used_ids);
                let inst_id = NodeId::from(inst_source_id.clone());
                let inst_node = NodeRecord {
                    id: inst_id.clone(),
                    source_id: Some(inst_source_id.clone()),
                    wire_guid: None,
                    parent: Some(former_parent_id.clone()),
                    order_key: orig_comp.order_key.clone(),
                    children: Vec::new(),
                    kind: NodeKind::Instance,
                    is_artboard: false,
                    name: orig_comp.name.clone(),
                    visible: orig_comp.visible,
                    locked: orig_comp.locked,
                    opacity: orig_comp.opacity,
                    blend_mode: orig_comp.blend_mode,
                    transform: orig_comp.transform,
                    width: orig_comp.width,
                    height: orig_comp.height,
                    rotation: orig_comp.rotation,
                    flip_x: orig_comp.flip_x,
                    flip_y: orig_comp.flip_y,
                    constraints: orig_comp.constraints,
                    layout_sizing_h: orig_comp.layout_sizing_h,
                    layout_sizing_v: orig_comp.layout_sizing_v,
                    layout_grow: orig_comp.layout_grow,
                    align_self: orig_comp.align_self,
                    layout_positioning_absolute: orig_comp.layout_positioning_absolute,
                    min_width: orig_comp.min_width,
                    max_width: orig_comp.max_width,
                    min_height: orig_comp.min_height,
                    max_height: orig_comp.max_height,
                    grid_placement: orig_comp.grid_placement,
                    component_id: Some(comp_id.clone()),
                    slot_name: orig_comp.slot_name.clone(),
                    pinned_modes: orig_comp.pinned_modes.clone(),
                    style_refs: orig_comp.style_refs.clone(),
                    variable_bindings: orig_comp.variable_bindings.clone(),
                    ..NodeRecord::default()
                };
                if let Some(parent_mod) = modules.get_mut(&parent_mod_path) {
                    if let Some(former_parent) = parent_mod.document.nodes.get_mut(former_parent_id)
                    {
                        if let Some(pos) = former_parent.children.iter().position(|c| c == comp_id)
                        {
                            former_parent.children[pos] = inst_id.clone();
                        } else {
                            former_parent.children.push(inst_id.clone());
                        }
                        former_parent.children.retain(|c| c != comp_id);
                    }
                    parent_mod.document.nodes.insert(inst_id.clone(), inst_node);
                }
                node_to_module.insert(inst_id, parent_mod_path.clone());
                source_to_module.insert(inst_source_id.as_str().to_owned(), parent_mod_path);

                if let Some(comp_mod_path) = node_to_module.get(comp_id).cloned()
                    && let Some(comp_mod) = modules.get_mut(&comp_mod_path)
                    && let Some(comp_node) = comp_mod.document.nodes.get_mut(comp_id)
                {
                    comp_node.transform = Transform2D::identity();
                    comp_node.layout_positioning_absolute = false;
                    comp_node.grid_placement = None;
                    comp_node.align_self = None;
                    comp_node.layout_grow = 0.0;
                    comp_node.slot_name = None;
                    comp_node.visible = true;
                    comp_node.locked = false;
                    comp_node.opacity = 1.0;
                    comp_node.rotation = 0.0;
                    comp_node.flip_x = false;
                    comp_node.flip_y = false;
                }
            }
            Some(ModuleKind::Page) => {
                if let Some(parent_mod) = modules.get_mut(&parent_mod_path) {
                    if let Some(former_parent) = parent_mod.document.nodes.get_mut(former_parent_id)
                    {
                        former_parent.children.retain(|c| c != comp_id);
                    }
                    if listed_roots.insert(comp_id.clone())
                        && let Some(page) = parent_mod.document.pages.first_mut()
                    {
                        page.root_children.push(comp_id.clone());
                    }
                }
            }
            _ => {
                if let Some(parent_mod) = modules.get_mut(&parent_mod_path)
                    && let Some(former_parent) = parent_mod.document.nodes.get_mut(former_parent_id)
                {
                    former_parent.children.retain(|c| c != comp_id);
                }
            }
        }
    }
}

fn collect_subtree_ids(
    doc: &AkDesignDocument,
    root_id: &NodeId,
    already_claimed: &BTreeSet<NodeId>,
) -> DesignResult<Vec<NodeId>> {
    let mut out = Vec::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![(root_id.clone(), 0usize)];
    while let Some((id, depth)) = stack.pop() {
        if already_claimed.contains(&id) {
            continue;
        }
        let Some(node) = doc.nodes.get(&id) else {
            continue;
        };
        if depth > MAX_AST_DEPTH {
            return Err(max_ast_depth_error(depth));
        }
        if !visited.insert(id.clone()) {
            continue;
        }
        out.push(id);
        let next_depth = depth.saturating_add(1);
        for child_id in node.children.iter().rev() {
            stack.push((child_id.clone(), next_depth));
        }
    }
    Ok(out)
}

fn map_nodes_to_pages(
    doc: &AkDesignDocument,
    page_paths: &[String],
    page_id_to_path: &BTreeMap<NodeId, String>,
) -> DesignResult<BTreeMap<NodeId, String>> {
    let mut out = BTreeMap::new();
    for (idx, page) in doc.pages.iter().enumerate() {
        let Some(path) = page_paths.get(idx) else {
            continue;
        };
        out.insert(page.id.clone(), path.clone());
        let mut stack: Vec<(NodeId, usize)> = page
            .root_children
            .iter()
            .map(|id| (id.clone(), 0))
            .collect();
        while let Some((id, depth)) = stack.pop() {
            if out.contains_key(&id) {
                continue;
            }
            let node = doc.nodes.get(&id);
            if node.is_some() && depth > MAX_AST_DEPTH {
                return Err(max_ast_depth_error(depth));
            }
            out.insert(id, path.clone());
            if let Some(node) = node {
                let next_depth = depth.saturating_add(1);
                for child_id in &node.children {
                    stack.push((child_id.clone(), next_depth));
                }
            }
        }
    }

    for id in doc.nodes.keys() {
        if out.contains_key(id) {
            continue;
        }
        let mut chain = BTreeSet::new();
        let mut cur = doc.nodes.get(id).and_then(|n| n.parent.as_ref());
        let mut depth = 0usize;
        let mut resolved = None;
        while let Some(parent_id) = cur {
            if !chain.insert(parent_id.clone()) {
                break;
            }
            if doc.nodes.contains_key(parent_id) {
                depth = depth.saturating_add(1);
                if depth > MAX_AST_DEPTH {
                    return Err(max_ast_depth_error(depth));
                }
            }
            if let Some(path) = out
                .get(parent_id)
                .or_else(|| page_id_to_path.get(parent_id))
            {
                resolved = Some(path.clone());
                break;
            }
            cur = doc.nodes.get(parent_id).and_then(|n| n.parent.as_ref());
        }
        if let Some(path) = resolved {
            out.insert(id.clone(), path);
        }
    }
    Ok(out)
}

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
    let starts_with_collection = |candidate: &str| {
        token_collections.iter().any(|col| {
            candidate
                .strip_prefix(col.as_str())
                .is_some_and(|r| r.starts_with('.'))
        })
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

pub(crate) fn qualify_node_tokens_and_styles(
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
        if let OverrideValue::Fills(paints) = &mut ov.value {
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
