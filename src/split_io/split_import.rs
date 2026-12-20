use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, AssetStore, EditPlan, ModuleKind, NodeId, NodeKind, PageMeta, ParsedModule,
    PlannedFileWrite, ProjectManifest, ProjectRules, UseDecl,
};
use crate::split_io::{
    check_source_size, disambiguate_filename, module_alias_from_path, node_uses_tokens_or_styles,
    precondition_for, serialize_fig_envelope_sidecar,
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

    let formatted = formatter.format(doc);
    check_source_size(formatted.len(), SINGLE_FILE_SIZE_LIMIT_LABEL)?;

    let mut writes = Vec::new();
    let main_rel = format!("{stem}.akdesign");
    writes.push(PlannedFileWrite {
        precondition: precondition_for(&main_rel, existing_digests),
        rel_path: main_rel,
        contents: formatted.into_bytes(),
    });

    if let Some(preserved) = &doc.preserved {
        let sidecar_rel = format!("{stem}.akdesign.fig-envelope.json");
        let sidecar_bytes = serialize_fig_envelope_sidecar(preserved, doc)?;
        writes.push(PlannedFileWrite {
            precondition: precondition_for(&sidecar_rel, existing_digests),
            rel_path: sidecar_rel,
            contents: sidecar_bytes,
        });
    }

    append_asset_writes(assets, existing_digests, &mut writes)?;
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

    let ordered_node_ids = discover_traversal_order(doc);
    let mut component_roots = Vec::new();
    let mut artboard_roots = Vec::new();
    for node_id in &ordered_node_ids {
        let Some(node) = doc.nodes.get(node_id) else {
            continue;
        };
        if has_extracted_ancestor(doc, node_id) {
            continue;
        }
        if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            component_roots.push(node_id.clone());
        } else if node.is_artboard {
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
        let subtree_ids = collect_subtree_ids(doc, &root_id, &claimed);
        let mut mod_nodes = BTreeMap::new();
        for id in subtree_ids {
            if let Some(node) = doc.nodes.get(&id) {
                claimed.insert(id.clone());
                node_to_module.insert(id.clone(), rel_path.clone());
                if let Some(sid) = &node.source_id {
                    source_to_module.insert(sid.as_str().to_owned(), rel_path.clone());
                }
                mod_nodes.insert(id, node.clone());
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
        let subtree_ids = collect_subtree_ids(doc, &root_id, &claimed);
        let mut mod_nodes = BTreeMap::new();
        for id in subtree_ids {
            if let Some(node) = doc.nodes.get(&id) {
                claimed.insert(id.clone());
                node_to_module.insert(id.clone(), rel_path.clone());
                if let Some(sid) = &node.source_id {
                    source_to_module.insert(sid.as_str().to_owned(), rel_path.clone());
                }
                mod_nodes.insert(id, node.clone());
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

    let node_to_page_path = map_nodes_to_pages(doc, &page_paths, &page_id_to_path);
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

    let mut writes = Vec::new();
    let manifest = ProjectManifest {
        name: if doc.name.trim().is_empty() {
            "untitled".to_owned()
        } else {
            doc.name.clone()
        },
        default_mode: None,
        rules: ProjectRules::default(),
        viewports: BTreeMap::new(),
        parity: None,
    };
    let manifest_toml = toml::to_string_pretty(&manifest)
        .map_err(|err| DesignError::Codec(format!("failed to serialize akdesign.toml: {err}")))?;
    writes.push(PlannedFileWrite {
        precondition: precondition_for("akdesign.toml", existing_digests),
        rel_path: "akdesign.toml".to_owned(),
        contents: manifest_toml.into_bytes(),
    });

    for (rel_path, module) in &modules {
        let formatted = formatter.format_module(module)?;
        check_source_size(formatted.len(), "MAX_SOURCE_BYTES")?;
        writes.push(PlannedFileWrite {
            precondition: precondition_for(rel_path, existing_digests),
            rel_path: rel_path.clone(),
            contents: formatted.into_bytes(),
        });
    }

    if let Some(preserved) = &doc.preserved {
        let sidecar_rel = "preservation/fig-envelope.json".to_owned();
        let sidecar_bytes = serialize_fig_envelope_sidecar(preserved, doc)?;
        writes.push(PlannedFileWrite {
            precondition: precondition_for(&sidecar_rel, existing_digests),
            rel_path: sidecar_rel,
            contents: sidecar_bytes,
        });
    }

    append_asset_writes(assets, existing_digests, &mut writes)?;
    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(EditPlan {
        description: format!("split-directory import `{}`", manifest.name),
        writes,
        deletes: Vec::new(),
    })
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

fn append_asset_writes(
    assets: &AssetStore,
    existing_digests: &BTreeMap<String, FileDigest>,
    writes: &mut Vec<PlannedFileWrite>,
) -> DesignResult<()> {
    for (sha256, bytes) in &assets.blobs {
        if sha256.is_empty()
            || sha256.contains('/')
            || sha256.contains('\\')
            || sha256.contains("..")
            || sha256.contains('\0')
        {
            return Err(DesignError::Validation(format!(
                "unsafe asset hash `{sha256}` in AssetStore"
            )));
        }
        let raw_ext = assets
            .meta
            .get(sha256)
            .map_or("bin", |m| m.ext.trim_start_matches('.'));
        let ext = if !raw_ext.is_empty()
            && raw_ext
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            raw_ext
        } else {
            "bin"
        };
        let rel_path = format!("assets/{sha256}.{ext}");
        writes.push(PlannedFileWrite {
            precondition: precondition_for(&rel_path, existing_digests),
            rel_path,
            contents: bytes.clone(),
        });
    }
    Ok(())
}

fn discover_traversal_order(doc: &AkDesignDocument) -> Vec<NodeId> {
    let mut order = Vec::with_capacity(doc.nodes.len());
    let mut visited = BTreeSet::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            dfs_order(doc, root_id, &mut visited, &mut order);
        }
    }
    for id in doc.nodes.keys() {
        dfs_order(doc, id, &mut visited, &mut order);
    }
    order
}

fn dfs_order(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    visited: &mut BTreeSet<NodeId>,
    order: &mut Vec<NodeId>,
) {
    if !visited.insert(node_id.clone()) {
        return;
    }
    let Some(node) = doc.nodes.get(node_id) else {
        return;
    };
    order.push(node_id.clone());
    for child_id in &node.children {
        dfs_order(doc, child_id, visited, order);
    }
}

fn has_extracted_ancestor(doc: &AkDesignDocument, node_id: &NodeId) -> bool {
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

fn collect_subtree_ids(
    doc: &AkDesignDocument,
    root_id: &NodeId,
    already_claimed: &BTreeSet<NodeId>,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![root_id.clone()];
    while let Some(id) = stack.pop() {
        if already_claimed.contains(&id) || !visited.insert(id.clone()) {
            continue;
        }
        let Some(node) = doc.nodes.get(&id) else {
            continue;
        };
        out.push(id);
        for child_id in node.children.iter().rev() {
            stack.push(child_id.clone());
        }
    }
    out
}

fn map_nodes_to_pages(
    doc: &AkDesignDocument,
    page_paths: &[String],
    page_id_to_path: &BTreeMap<NodeId, String>,
) -> BTreeMap<NodeId, String> {
    let mut out = BTreeMap::new();
    for (idx, page) in doc.pages.iter().enumerate() {
        let Some(path) = page_paths.get(idx) else {
            continue;
        };
        out.insert(page.id.clone(), path.clone());
        let mut stack: Vec<NodeId> = page.root_children.clone();
        while let Some(id) = stack.pop() {
            if out.contains_key(&id) {
                continue;
            }
            out.insert(id.clone(), path.clone());
            if let Some(node) = doc.nodes.get(&id) {
                for child_id in &node.children {
                    stack.push(child_id.clone());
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
        let mut resolved = None;
        while let Some(parent_id) = cur {
            if !chain.insert(parent_id.clone()) {
                break;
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
    out
}

pub(crate) fn wire_module_uses(
    modules: &mut BTreeMap<String, ParsedModule>,
    node_to_module: &BTreeMap<NodeId, String>,
    source_to_module: &BTreeMap<String, String>,
    has_tokens: bool,
) {
    let component_name_to_module = build_component_name_index(modules);
    let module_keys: Vec<String> = modules.keys().cloned().collect();

    for rel_path in module_keys {
        let Some(module) = modules.get(&rel_path) else {
            continue;
        };
        if module.kind == ModuleKind::Token {
            continue;
        }

        let mut needed_paths: BTreeSet<String> = BTreeSet::new();
        if has_tokens
            && module
                .document
                .nodes
                .values()
                .any(node_uses_tokens_or_styles)
        {
            needed_paths.insert("tokens/tokens.akdesign".to_owned());
        }

        for node in module.document.nodes.values() {
            if node.kind == NodeKind::Instance
                && let Some(comp_id) = &node.component_id
                && let Some(target_mod) = resolve_component_target_module(
                    comp_id,
                    module,
                    node_to_module,
                    source_to_module,
                    &component_name_to_module,
                )
                && target_mod != rel_path
            {
                needed_paths.insert(target_mod);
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
            merge_uses_preserving_aliases(&mut module_mut.uses, &needed_paths);
        }
    }
}

fn build_component_name_index(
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

fn resolve_component_target_module(
    comp_id: &NodeId,
    owner: &ParsedModule,
    node_to_module: &BTreeMap<NodeId, String>,
    source_to_module: &BTreeMap<String, String>,
    component_name_to_module: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(path) = node_to_module.get(comp_id) {
        return Some(path.clone());
    }
    if let Some(path) = source_to_module.get(comp_id.as_str()) {
        return Some(path.clone());
    }
    if let Some((alias, _)) = comp_id.as_str().split_once('.')
        && let Some(existing) = owner.uses.iter().find(|u| u.alias == alias)
    {
        return Some(existing.module_path.clone());
    }
    component_name_to_module.get(comp_id.as_str()).cloned()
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
