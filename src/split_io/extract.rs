use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, EditPlan, FilePrecondition, ModuleKind, NodeId, NodeKind, NodeRecord,
    ParsedModule, PlannedFileWrite, SourceId, SplitProject, Transform2D, UseDecl,
};
use crate::split_io::split_import::disambiguate_alias;
use crate::split_io::{
    check_source_size, disambiguate_source_id, is_kebab_case, is_pascal_case,
    node_uses_tokens_or_styles, require_existing_precondition,
};
use crate::traits::DesignFormatter;

pub fn extract_component(
    project: &SplitProject,
    node_id: &NodeId,
    target_kebab_path: &str,
    pascal_name: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    let kebab_stem = validate_component_target_path(target_kebab_path)?;
    if !is_pascal_case(pascal_name) {
        return Err(DesignError::Validation(format!(
            "invalid component name `{pascal_name}`: expected PascalCase `^[A-Z][A-Za-z0-9]*$`"
        )));
    }
    if project.modules.contains_key(target_kebab_path)
        || existing_digests.contains_key(target_kebab_path)
    {
        return Err(DesignError::Validation(format!(
            "target component path `{target_kebab_path}` already exists"
        )));
    }

    let (owner_rel_path, owner_module) = project
        .modules
        .iter()
        .find(|(_, module)| module.document.nodes.contains_key(node_id))
        .map(|(path, module)| (path.clone(), module))
        .ok_or_else(|| {
            DesignError::NotFound(format!("node `{node_id}` not found in split project"))
        })?;

    let root_node = owner_module
        .document
        .nodes
        .get(node_id)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;

    if matches!(root_node.kind, NodeKind::Component | NodeKind::ComponentSet) {
        return Err(DesignError::Validation(format!(
            "node `{node_id}` is already a component and cannot be extracted"
        )));
    }
    if root_node.is_artboard {
        return Err(DesignError::Validation(format!(
            "node `{node_id}` is an artboard root and cannot be extracted as a component"
        )));
    }

    let owner_precondition = require_existing_precondition(&owner_rel_path, existing_digests)?;

    let subtree_ids = collect_owner_subtree(owner_module, node_id)?;
    let descendant_ids: BTreeSet<NodeId> = subtree_ids.iter().skip(1).cloned().collect();

    let mut used_ids = collect_project_ids(project, &descendant_ids);
    let comp_source_id = disambiguate_source_id(kebab_stem, &mut used_ids);
    let comp_node_id = NodeId::from(comp_source_id.clone());

    let mut extracted_nodes: BTreeMap<NodeId, NodeRecord> = BTreeMap::new();
    let mut comp_root = root_node.clone();
    comp_root.id = comp_node_id.clone();
    comp_root.source_id = Some(comp_source_id);
    comp_root.wire_guid = None;
    comp_root.kind = NodeKind::Component;
    comp_root.name = pascal_name.to_owned();
    comp_root.parent = None;
    comp_root.is_artboard = false;
    comp_root.transform = Transform2D::identity();
    extracted_nodes.insert(comp_node_id.clone(), comp_root);

    for desc_id in &descendant_ids {
        if let Some(desc_node) = owner_module.document.nodes.get(desc_id) {
            let mut cloned = desc_node.clone();
            if cloned.parent.as_ref() == Some(node_id) {
                cloned.parent = Some(comp_node_id.clone());
            }
            extracted_nodes.insert(desc_id.clone(), cloned);
        }
    }

    let mut extracted_slots = BTreeMap::new();
    if let Some(root_slots) = owner_module.slots.get(node_id) {
        extracted_slots.insert(comp_node_id.clone(), root_slots.clone());
    }
    for desc_id in &descendant_ids {
        if let Some(slots) = owner_module.slots.get(desc_id) {
            extracted_slots.insert(desc_id.clone(), slots.clone());
        }
    }

    let mut extracted_slot_fills = BTreeMap::new();
    for desc_id in &descendant_ids {
        if let Some(fills) = owner_module.slot_fills.get(desc_id) {
            extracted_slot_fills.insert(desc_id.clone(), fills.clone());
        }
    }

    let mut extracted_code_connect = BTreeMap::new();
    let descendant_id_strings: BTreeSet<&str> = descendant_ids.iter().map(NodeId::as_str).collect();
    for (key, entry) in &owner_module.document.code_connect {
        if descendant_id_strings.contains(entry.node_id.as_str())
            || descendant_id_strings.contains(key.as_str())
        {
            extracted_code_connect.insert(key.clone(), entry.clone());
        }
    }

    let extracted_uses = collect_referenced_uses(project, owner_module, &extracted_nodes);

    let new_component_module = ParsedModule {
        kind: ModuleKind::Component,
        rel_path: target_kebab_path.to_owned(),
        uses: extracted_uses,
        slots: extracted_slots,
        slot_fills: extracted_slot_fills,
        document: AkDesignDocument {
            name: owner_module.document.name.clone(),
            version: owner_module.document.version,
            color_profile: owner_module.document.color_profile,
            nodes: extracted_nodes,
            code_connect: extracted_code_connect,
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref: owner_module.preservation_ref.clone(),
    };

    let mut updated_owner = owner_module.clone();
    for desc_id in &descendant_ids {
        updated_owner.document.nodes.remove(desc_id);
        updated_owner.slots.remove(desc_id);
        updated_owner.slot_fills.remove(desc_id);
        updated_owner.spans.remove(desc_id);
    }
    updated_owner.slots.remove(node_id);
    updated_owner.document.code_connect.retain(|key, entry| {
        !descendant_id_strings.contains(entry.node_id.as_str())
            && !descendant_id_strings.contains(key.as_str())
    });

    let mut used_aliases: BTreeSet<String> = updated_owner
        .uses
        .iter()
        .map(|decl| decl.alias.clone())
        .collect();
    let alias = disambiguate_alias(kebab_stem, &mut used_aliases);
    updated_owner.uses.push(UseDecl {
        module_path: target_kebab_path.to_owned(),
        alias: alias.clone(),
        span: None,
    });
    updated_owner
        .uses
        .sort_by(|a, b| a.module_path.cmp(&b.module_path));

    let instance_node = NodeRecord {
        id: root_node.id.clone(),
        source_id: root_node.source_id.clone(),
        wire_guid: root_node.wire_guid,
        parent: root_node.parent.clone(),
        order_key: root_node.order_key.clone(),
        children: Vec::new(),
        kind: NodeKind::Instance,
        is_artboard: false,
        name: root_node.name.clone(),
        visible: root_node.visible,
        locked: root_node.locked,
        opacity: root_node.opacity,
        blend_mode: root_node.blend_mode,
        transform: root_node.transform,
        width: root_node.width,
        height: root_node.height,
        rotation: root_node.rotation,
        flip_x: root_node.flip_x,
        flip_y: root_node.flip_y,
        constraints: root_node.constraints,
        layout_sizing_h: root_node.layout_sizing_h,
        layout_sizing_v: root_node.layout_sizing_v,
        layout_grow: root_node.layout_grow,
        align_self: root_node.align_self,
        layout_positioning_absolute: root_node.layout_positioning_absolute,
        min_width: root_node.min_width,
        max_width: root_node.max_width,
        min_height: root_node.min_height,
        max_height: root_node.max_height,
        grid_placement: root_node.grid_placement,
        component_id: Some(NodeId::new(format!("{alias}.{pascal_name}"))),
        slot_name: root_node.slot_name.clone(),
        pinned_modes: root_node.pinned_modes.clone(),
        ..NodeRecord::default()
    };
    updated_owner
        .document
        .nodes
        .insert(node_id.clone(), instance_node);

    let new_component_src = formatter.format_module(&new_component_module)?;
    check_source_size(new_component_src.len(), "MAX_SOURCE_BYTES")?;
    let updated_owner_src = formatter.format_module(&updated_owner)?;
    check_source_size(updated_owner_src.len(), "MAX_SOURCE_BYTES")?;

    let mut writes = vec![
        PlannedFileWrite {
            rel_path: target_kebab_path.to_owned(),
            contents: new_component_src.into_bytes(),
            precondition: FilePrecondition::Absent,
        },
        PlannedFileWrite {
            rel_path: owner_rel_path,
            contents: updated_owner_src.into_bytes(),
            precondition: owner_precondition,
        },
    ];
    writes.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(EditPlan {
        description: format!("extract component `{pascal_name}` to `{target_kebab_path}`"),
        writes,
        deletes: Vec::new(),
    })
}

fn validate_component_target_path(target_kebab_path: &str) -> DesignResult<&str> {
    if target_kebab_path.contains('\0')
        || target_kebab_path.contains('\\')
        || target_kebab_path.contains("..")
    {
        return Err(DesignError::Validation(format!(
            "invalid component path `{target_kebab_path}`: must be `components/<kebab-name>.akdesign`"
        )));
    }
    let Some(stem) = target_kebab_path
        .strip_prefix("components/")
        .and_then(|rest| rest.strip_suffix(".akdesign"))
    else {
        return Err(DesignError::Validation(format!(
            "invalid component path `{target_kebab_path}`: must match `components/<kebab-name>.akdesign`"
        )));
    };
    if stem.contains('/') || !is_kebab_case(stem) {
        return Err(DesignError::Validation(format!(
            "invalid component filename `{stem}` in `{target_kebab_path}`: expected strict kebab-case `^[a-z][a-z0-9-]*$`"
        )));
    }
    Ok(stem)
}

fn collect_owner_subtree(owner: &ParsedModule, root_id: &NodeId) -> DesignResult<Vec<NodeId>> {
    let mut order = Vec::new();
    let mut visited = BTreeSet::new();
    let mut active = BTreeSet::new();
    dfs_owner_subtree(owner, root_id, &mut active, &mut visited, &mut order)?;
    Ok(order)
}

fn dfs_owner_subtree(
    owner: &ParsedModule,
    node_id: &NodeId,
    active: &mut BTreeSet<NodeId>,
    visited: &mut BTreeSet<NodeId>,
    order: &mut Vec<NodeId>,
) -> DesignResult<()> {
    if !active.insert(node_id.clone()) {
        return Err(DesignError::Validation(format!(
            "cycle detected while extracting subtree at node `{node_id}`"
        )));
    }
    if !visited.insert(node_id.clone()) {
        active.remove(node_id);
        return Ok(());
    }
    let node = owner.document.nodes.get(node_id).ok_or_else(|| {
        DesignError::Validation(format!(
            "dangling descendant `{node_id}` inside `{}`",
            owner.rel_path
        ))
    })?;
    order.push(node_id.clone());
    for child_id in &node.children {
        dfs_owner_subtree(owner, child_id, active, visited, order)?;
    }
    active.remove(node_id);
    Ok(())
}

fn collect_project_ids(
    project: &SplitProject,
    moving_descendants: &BTreeSet<NodeId>,
) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for module in project.modules.values() {
        for (id, node) in &module.document.nodes {
            if moving_descendants.contains(id) {
                continue;
            }
            ids.insert(id.as_str().to_owned());
            if let Some(sid) = &node.source_id {
                ids.insert(sid.as_str().to_owned());
            }
        }
    }
    ids
}

fn collect_referenced_uses(
    project: &SplitProject,
    owner_module: &ParsedModule,
    extracted_nodes: &BTreeMap<NodeId, NodeRecord>,
) -> Vec<UseDecl> {
    let needs_tokens = extracted_nodes.values().any(node_uses_tokens_or_styles);
    let mut referenced_aliases: BTreeSet<&str> = BTreeSet::new();
    let mut referenced_comp_ids: BTreeSet<&NodeId> = BTreeSet::new();

    for node in extracted_nodes.values() {
        if node.kind == NodeKind::Instance
            && let Some(comp_id) = &node.component_id
        {
            referenced_comp_ids.insert(comp_id);
            if let Some((alias, _)) = comp_id.as_str().split_once('.') {
                referenced_aliases.insert(alias);
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_paths = BTreeSet::new();
    for decl in &owner_module.uses {
        let is_token_use = decl.module_path.starts_with("tokens/") || decl.alias == "tokens";
        let alias_used = referenced_aliases.contains(decl.alias.as_str());
        let direct_target_used = project
            .modules
            .get(&decl.module_path)
            .is_some_and(|target| {
                referenced_comp_ids.iter().any(|comp_id| {
                    target.document.nodes.contains_key(*comp_id)
                        || target.document.nodes.values().any(|n| {
                            n.source_id.as_ref().map(SourceId::as_str) == Some(comp_id.as_str())
                        })
                })
            });
        if ((is_token_use && needs_tokens) || alias_used || direct_target_used)
            && seen_paths.insert(decl.module_path.clone())
        {
            out.push(decl.clone());
        }
    }
    out.sort_by(|a, b| a.module_path.cmp(&b.module_path));
    out
}
