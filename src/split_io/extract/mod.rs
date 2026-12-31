mod plan;
mod rewrite;

use std::collections::{BTreeMap, BTreeSet};

pub(crate) use plan::Extraction;
use plan::{IdTrail, owner_digest};
use rewrite::{
    collect_and_validate_extracted_uses, validate_enclosing_component_overrides,
    validate_no_unresolved_local_dependencies,
};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, BlendMode, EditPlan, ModuleKind, NodeId, NodeKind, NodeRecord, ParsedModule,
    SourceId, SplitProject, Transform2D, UseDecl, local_id, node_address, split_address,
    split_scoped_id,
};
use crate::limits::DesignLimits;
use crate::linker::graph::{classify_module_path, validate_folder_dag_edge};
use crate::linker::scope::{localize_selected_modules, scope_modules};
use crate::source_path::{ensure_free_of_twin, is_source_path, strip_source_ext};
use crate::split_io::split_import::{
    SYMBOL_ONLY_PAGE_ALIAS_PREFIX, aliases_place_masters, disambiguate_alias,
};
use crate::split_io::{disambiguate_source_id, is_kebab_case, is_pascal_case};
use crate::traits::DesignFormatter;

/// As [`extract_component_with_limits`] with the default limits.
pub fn extract_component(
    project: &SplitProject,
    node_id: &NodeId,
    target_kebab_path: &str,
    pascal_name: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
) -> DesignResult<EditPlan> {
    extract_component_with_limits(
        project,
        node_id,
        target_kebab_path,
        pascal_name,
        existing_digests,
        formatter,
        &DesignLimits::default(),
    )
}

/// Plans to move `node_id` to a component file, printed by `formatter` from the modules alone.
///
/// Modules hold no comments, so the plan has none either. To change files that a user wrote, use
/// [`DesignEngine::extract`](crate::engine::DesignEngine::extract), which keeps them.
///
/// # Errors
/// Returns [`DesignError::Validation`] if the node cannot move or the path or name is invalid,
/// [`DesignError::NotFound`] without such a node, and limit or formatter errors.
pub fn extract_component_with_limits(
    project: &SplitProject,
    node_id: &NodeId,
    target_kebab_path: &str,
    pascal_name: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
    formatter: &dyn DesignFormatter,
    limits: &DesignLimits,
) -> DesignResult<EditPlan> {
    let limits = &limits.clamped_to_hard_ceilings();
    let extraction = Extraction::new(
        project,
        node_id,
        target_kebab_path,
        pascal_name,
        existing_digests,
        limits,
    )?;
    extraction.into_edit_plan_without_comments(formatter, limits)
}

impl Extraction {
    /// Checks that `node_id` can move to `target_kebab_path` and makes the modules of both files.
    pub(crate) fn new(
        project: &SplitProject,
        node_id: &NodeId,
        target_kebab_path: &str,
        pascal_name: &str,
        existing_digests: &BTreeMap<String, FileDigest>,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        extract_modules(
            project,
            node_id,
            target_kebab_path,
            pascal_name,
            existing_digests,
            &limits.clamped_to_hard_ceilings(),
        )
    }
}

fn extract_modules(
    project: &SplitProject,
    node_id: &NodeId,
    target_kebab_path: &str,
    pascal_name: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
    limits: &DesignLimits,
) -> DesignResult<Extraction> {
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
    ensure_free_of_twin(target_kebab_path, |twin| {
        project.modules.contains_key(twin) || existing_digests.contains_key(twin)
    })?;

    let scoped = scope_modules(
        &project.modules,
        &project.manifest,
        project.preservation.as_deref(),
    )?;
    let working_modules = scoped.as_ref().map_or(&project.modules, |s| &s.modules);

    let (owner_rel_path, resolved_node_id) = resolve_extract_target(working_modules, node_id)?;
    let node_id = &resolved_node_id;
    let owner_module = working_modules
        .get(&owner_rel_path)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;

    let root_node = owner_module
        .document
        .nodes
        .get(node_id)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;

    if matches!(
        root_node.kind,
        NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Document
            | NodeKind::Canvas
            | NodeKind::Instance
    ) {
        return Err(DesignError::Validation(format!(
            "node `{node_id}` of kind {:?} cannot be extracted as a component",
            root_node.kind
        )));
    }
    if root_node.is_artboard {
        return Err(DesignError::Validation(format!(
            "node `{node_id}` is an artboard root and cannot be extracted as a component"
        )));
    }
    if root_node.is_mask {
        return Err(DesignError::Validation(format!(
            "node `{node_id}` is a mask layer and cannot be extracted as a component without breaking sibling masking"
        )));
    }

    let owner_digest = owner_digest(&owner_rel_path, existing_digests)?;
    let projected_files = project
        .modules
        .len()
        .saturating_add(2)
        .saturating_add(usize::from(project.preservation.is_some()));
    if projected_files > limits.max_project_files {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: projected_files as u64,
            max: limits.max_project_files as u64,
        });
    }

    validate_owner_can_import_component(
        node_id,
        &owner_rel_path,
        owner_module.kind,
        target_kebab_path,
    )?;
    validate_use_aliases(&owner_rel_path, &owner_module.uses)?;

    let subtree_ids = collect_owner_subtree(owner_module, node_id)?;
    let descendant_ids: BTreeSet<NodeId> = subtree_ids.iter().skip(1).cloned().collect();

    for desc_id in &descendant_ids {
        if let Some(desc_node) = owner_module.document.nodes.get(desc_id) {
            if desc_node.is_artboard {
                return Err(DesignError::Validation(format!(
                    "subtree under `{node_id}` contains artboard descendant `{desc_id}` and cannot be extracted as a component"
                )));
            }
            if matches!(desc_node.kind, NodeKind::Document | NodeKind::Canvas) {
                return Err(DesignError::Validation(format!(
                    "subtree under `{node_id}` contains {:?} descendant `{desc_id}` and cannot be extracted as a component",
                    desc_node.kind
                )));
            }
        }
    }

    validate_enclosing_component_overrides(
        working_modules,
        &owner_rel_path,
        owner_module,
        root_node,
        &descendant_ids,
    )?;

    let mut used_ids = if scoped.is_some() {
        collect_extracted_file_ids(owner_module, &descendant_ids)
    } else {
        collect_project_ids(working_modules)
    };
    let comp_source_id = disambiguate_source_id(kebab_stem, &mut used_ids);
    let comp_node_id = NodeId::from(comp_source_id.clone());

    let mut extracted_nodes: BTreeMap<NodeId, NodeRecord> = BTreeMap::new();
    let content_parent_id = if matches!(
        root_node.kind,
        NodeKind::Frame | NodeKind::Group | NodeKind::Section
    ) {
        let mut comp_root = root_node.clone();
        comp_root.id = comp_node_id.clone();
        comp_root.source_id = Some(comp_source_id);
        comp_root.wire_guid = None;
        comp_root.kind = NodeKind::Component;
        comp_root.name = pascal_name.to_owned();
        comp_root.parent = None;
        comp_root.is_artboard = false;
        comp_root.transform = Transform2D::identity();
        comp_root.layout_positioning_absolute = false;
        comp_root.grid_placement = None;
        comp_root.align_self = None;
        comp_root.layout_grow = 0.0;
        comp_root.slot_name = None;
        extracted_nodes.insert(comp_node_id.clone(), comp_root);
        comp_node_id
    } else {
        let child_source_id = disambiguate_source_id(
            &format!("{}.content", comp_source_id.as_str()),
            &mut used_ids,
        );
        let child_node_id = NodeId::from(child_source_id.clone());
        let comp_root = NodeRecord {
            id: comp_node_id.clone(),
            source_id: Some(comp_source_id),
            wire_guid: None,
            parent: None,
            order_key: "000000".to_owned(),
            children: vec![child_node_id.clone()],
            kind: NodeKind::Component,
            is_artboard: false,
            name: pascal_name.to_owned(),
            width: root_node.width,
            height: root_node.height,
            ..NodeRecord::default()
        };
        let mut wrapped_child = root_node.clone();
        wrapped_child.id = child_node_id.clone();
        wrapped_child.source_id = Some(child_source_id);
        wrapped_child.wire_guid = None;
        wrapped_child.parent = Some(comp_node_id.clone());
        wrapped_child.order_key = "000000".to_owned();
        wrapped_child.is_artboard = false;
        wrapped_child.transform = Transform2D::identity();
        wrapped_child.visible = true;
        wrapped_child.locked = false;
        if wrapped_child.states_opacity() {
            wrapped_child.state_opacity(1.0);
        }
        wrapped_child.blend_mode = BlendMode::PassThrough;
        wrapped_child.rotation = 0.0;
        wrapped_child.flip_x = false;
        wrapped_child.flip_y = false;
        wrapped_child.matrix = None;
        wrapped_child.layout_positioning_absolute = false;
        wrapped_child.grid_placement = None;
        wrapped_child.align_self = None;
        wrapped_child.layout_grow = 0.0;
        wrapped_child.slot_name = None;
        extracted_nodes.insert(comp_node_id, comp_root);
        extracted_nodes.insert(child_node_id.clone(), wrapped_child);
        child_node_id
    };

    for desc_id in &descendant_ids {
        if let Some(desc_node) = owner_module.document.nodes.get(desc_id) {
            let mut cloned = desc_node.clone();
            if cloned.parent.as_ref() == Some(node_id) {
                cloned.parent = Some(content_parent_id.clone());
            }
            extracted_nodes.insert(desc_id.clone(), cloned);
        }
    }

    validate_no_unresolved_local_dependencies(
        node_id,
        &owner_rel_path,
        owner_module,
        &extracted_nodes,
        target_kebab_path,
    )?;

    let mut extracted_slots = BTreeMap::new();
    if let Some(root_slots) = owner_module.slots.get(node_id) {
        extracted_slots.insert(content_parent_id.clone(), root_slots.clone());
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

    let extracted_uses = collect_and_validate_extracted_uses(
        working_modules,
        node_id,
        &owner_rel_path,
        owner_module,
        &extracted_nodes,
        target_kebab_path,
    )?;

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
        made_ids: Vec::new(),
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
    let is_placed_by_alias = updated_owner.kind == ModuleKind::Page
        && aliases_place_masters(&project.manifest, project.preservation.is_some());
    let prefix = if is_placed_by_alias {
        SYMBOL_ONLY_PAGE_ALIAS_PREFIX
    } else {
        ""
    };
    let alias = disambiguate_alias(&format!("{prefix}{kebab_stem}"), &mut used_aliases);
    updated_owner.uses.push(UseDecl {
        module_path: target_kebab_path.to_owned(),
        alias: alias.clone(),
        span: None,
    });
    updated_owner.uses.sort_by(|a, b| {
        a.module_path
            .cmp(&b.module_path)
            .then_with(|| a.alias.cmp(&b.alias))
    });
    validate_use_aliases(&owner_rel_path, &updated_owner.uses)?;

    let mut instance_node = NodeRecord {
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
        blend_mode: root_node.blend_mode,
        transform: root_node.transform,
        width: root_node.width,
        height: root_node.height,
        rotation: root_node.rotation,
        flip_x: root_node.flip_x,
        flip_y: root_node.flip_y,
        matrix: root_node.matrix,
        constraints: root_node.constraints,
        auto_layout: None,
        layout_sizing_h: root_node.layout_sizing_h,
        layout_sizing_v: root_node.layout_sizing_v,
        layout_grow: root_node.layout_grow,
        align_self: root_node.align_self,
        layout_positioning_absolute: root_node.layout_positioning_absolute,
        min_width: root_node.min_width,
        max_width: root_node.max_width,
        min_height: root_node.min_height,
        max_height: root_node.max_height,
        proportions: root_node.proportions,
        grid_placement: root_node.grid_placement,
        component_id: Some(NodeId::new(format!("{alias}.{pascal_name}"))),
        slot_name: root_node.slot_name.clone(),
        pinned_modes: root_node.pinned_modes.clone(),
        ..NodeRecord::default()
    };
    if root_node.opacity != 1.0 {
        instance_node.state_opacity(root_node.opacity);
    }
    updated_owner
        .document
        .nodes
        .insert(node_id.clone(), instance_node);

    let mut localized = None;
    let (component, owner) = if scoped.is_some() {
        let mut targets = BTreeMap::from([
            (target_kebab_path.to_owned(), new_component_module),
            (owner_rel_path.clone(), updated_owner),
        ]);
        localized = Some(localize_selected_modules(&mut targets, working_modules));
        let new_comp = targets.remove(target_kebab_path).ok_or_else(|| {
            DesignError::Validation("missing extracted component module".to_owned())
        })?;
        let upd_owner = targets
            .remove(&owner_rel_path)
            .ok_or_else(|| DesignError::Validation("missing updated owner module".to_owned()))?;
        (new_comp, upd_owner)
    } else {
        (new_component_module, updated_owner)
    };
    let source = project.modules.get(&owner_rel_path).ok_or_else(|| {
        DesignError::NotFound(format!("module `{owner_rel_path}` not found in project"))
    })?;
    let nodes = IdTrail {
        source,
        owner_rel_path: &owner_rel_path,
        component_rel_path: target_kebab_path,
        root: (node_id, &content_parent_id),
        descendants: &descendant_ids,
        localized: localized.as_ref(),
    }
    .follow()?;

    Ok(Extraction {
        owner_rel_path,
        owner_digest,
        owner,
        component,
        component_name: pascal_name.to_owned(),
        nodes,
    })
}

fn validate_component_target_path(target_kebab_path: &str) -> DesignResult<&str> {
    if target_kebab_path.contains('\0')
        || target_kebab_path.contains('\\')
        || target_kebab_path.contains("..")
    {
        return Err(DesignError::Validation(format!(
            "invalid component path `{target_kebab_path}`: must be `components/<kebab-name>.akd`"
        )));
    }
    let Some(stem) = target_kebab_path
        .strip_prefix("components/")
        .and_then(strip_source_ext)
    else {
        return Err(DesignError::Validation(format!(
            "invalid component path `{target_kebab_path}`: must match `components/<kebab-name>.akd`"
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

fn resolve_extract_target(
    modules: &BTreeMap<String, ParsedModule>,
    raw_id: &NodeId,
) -> DesignResult<(String, NodeId)> {
    let raw = raw_id.as_str();
    if let Some((want_path, want_local)) = split_address(raw) {
        if let Some(module) = modules.get(want_path)
            && let Some((matched_id, _)) = module.document.nodes.iter().find(|(id, node)| {
                id.as_str() == want_local
                    || local_id(id).as_ref() == want_local
                    || node.source_id.as_ref().map(SourceId::as_str) == Some(want_local)
            })
        {
            return Ok((want_path.to_owned(), matched_id.clone()));
        }
        return Err(DesignError::NotFound(format!(
            "node `{raw}` not found in split project"
        )));
    }

    if split_scoped_id(raw).is_some() {
        for (rel_path, module) in modules {
            if module.document.nodes.contains_key(raw_id) {
                return Ok((rel_path.clone(), raw_id.clone()));
            }
        }
        return Err(DesignError::NotFound(format!(
            "node `{raw}` not found in split project"
        )));
    }

    let mut matches: Vec<(String, NodeId)> = Vec::new();
    for (rel_path, module) in modules {
        for (id, node) in &module.document.nodes {
            if id.as_str() == raw
                || local_id(id).as_ref() == raw
                || node.source_id.as_ref().map(SourceId::as_str) == Some(raw)
            {
                matches.push((rel_path.clone(), id.clone()));
            }
        }
    }
    match matches.len() {
        0 => Err(DesignError::NotFound(format!(
            "node `{raw}` not found in split project"
        ))),
        1 => match matches.into_iter().next() {
            Some(found) => Ok(found),
            None => Err(DesignError::NotFound(format!(
                "node `{raw}` not found in split project"
            ))),
        },
        _ => {
            let mut addresses: Vec<String> = matches
                .iter()
                .map(|(path, id)| node_address(path, local_id(id).as_ref()))
                .collect();
            addresses.sort();
            let listed = addresses
                .iter()
                .map(|addr| format!("`{addr}`"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(DesignError::InvalidParams(format!(
                "node `{raw}` is ambiguous: {listed}"
            )))
        }
    }
}

fn collect_extracted_file_ids(
    owner: &ParsedModule,
    descendant_ids: &BTreeSet<NodeId>,
) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for desc_id in descendant_ids {
        ids.insert(local_id(desc_id).into_owned());
        if let Some(node) = owner.document.nodes.get(desc_id)
            && let Some(sid) = &node.source_id
        {
            ids.insert(sid.as_str().to_owned());
        }
    }
    ids
}

fn collect_project_ids(modules: &BTreeMap<String, ParsedModule>) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for module in modules.values() {
        for (id, node) in &module.document.nodes {
            ids.insert(id.as_str().to_owned());
            if let Some(sid) = &node.source_id {
                ids.insert(sid.as_str().to_owned());
            }
        }
    }
    ids
}

pub(super) fn classify_validated_module_path(
    node_id: &NodeId,
    rel_path: &str,
) -> DesignResult<ModuleKind> {
    if !is_source_path(rel_path) {
        return Err(DesignError::Validation(format!(
            "cannot extract `{node_id}`: module path `{rel_path}` must end with `.akd` (or `.akdesign`)"
        )));
    }
    classify_module_path(rel_path, false).map_err(|err| {
        DesignError::Validation(format!(
            "cannot extract `{node_id}`: invalid module path `{rel_path}`: {err}"
        ))
    })
}

pub(super) fn validate_extraction_dag_edge(
    node_id: &NodeId,
    from_kind: ModuleKind,
    to_kind: ModuleKind,
    from_path: &str,
    to_path: &str,
) -> DesignResult<()> {
    validate_folder_dag_edge(from_kind, to_kind, from_path, to_path)
        .map_err(|err| DesignError::Validation(format!("cannot extract `{node_id}`: {err}")))
}

fn validate_owner_can_import_component(
    node_id: &NodeId,
    owner_rel_path: &str,
    owner_kind: ModuleKind,
    target_kebab_path: &str,
) -> DesignResult<()> {
    let path_kind = classify_validated_module_path(node_id, owner_rel_path)?;
    validate_extraction_dag_edge(
        node_id,
        path_kind,
        ModuleKind::Component,
        owner_rel_path,
        target_kebab_path,
    )?;
    if owner_kind != path_kind {
        validate_extraction_dag_edge(
            node_id,
            owner_kind,
            ModuleKind::Component,
            owner_rel_path,
            target_kebab_path,
        )?;
    }
    Ok(())
}

pub(super) fn validate_use_aliases(module_path: &str, uses: &[UseDecl]) -> DesignResult<()> {
    let mut seen_aliases: BTreeSet<&str> = BTreeSet::new();
    for decl in uses {
        if decl.alias.trim().is_empty() {
            return Err(DesignError::Validation(format!(
                "module `{module_path}` has a `use` declaration with an empty alias"
            )));
        }
        if !seen_aliases.insert(decl.alias.as_str()) {
            return Err(DesignError::Validation(format!(
                "module `{module_path}` declares duplicate import alias `{}`",
                decl.alias
            )));
        }
    }
    Ok(())
}
