use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, BlendMode, EditPlan, FilePrecondition, ModuleKind, NodeId, NodeKind,
    NodeRecord, OverrideValue, Paint, PaintKind, ParsedModule, PlannedFileWrite, SourceId,
    SplitProject, Transform2D, UseDecl,
};
use crate::linker::graph::{classify_module_path, validate_folder_dag_edge};
use crate::split_io::split_import::disambiguate_alias;
use crate::split_io::{
    check_source_size, disambiguate_source_id, is_kebab_case, is_pascal_case,
    require_existing_precondition,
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

    let owner_precondition = require_existing_precondition(&owner_rel_path, existing_digests)?;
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
        project,
        &owner_rel_path,
        owner_module,
        root_node,
        &descendant_ids,
    )?;

    let mut used_ids = collect_project_ids(project);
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
        wrapped_child.opacity = 1.0;
        wrapped_child.blend_mode = BlendMode::PassThrough;
        wrapped_child.rotation = 0.0;
        wrapped_child.flip_x = false;
        wrapped_child.flip_y = false;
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
        extracted_slots.insert(content_parent_id, root_slots.clone());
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
        project,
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
    updated_owner.uses.sort_by(|a, b| {
        a.module_path
            .cmp(&b.module_path)
            .then_with(|| a.alias.cmp(&b.alias))
    });
    validate_use_aliases(&owner_rel_path, &updated_owner.uses)?;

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

fn validate_no_unresolved_local_dependencies(
    extracted_root_id: &NodeId,
    owner_rel_path: &str,
    owner_module: &ParsedModule,
    extracted_nodes: &BTreeMap<NodeId, NodeRecord>,
    target_kebab_path: &str,
) -> DesignResult<()> {
    let imported_external_aliases: BTreeSet<&str> = owner_module
        .uses
        .iter()
        .filter(|u| u.module_path != owner_rel_path)
        .map(|u| u.alias.as_str())
        .collect();

    for inst in extracted_nodes.values() {
        if inst.kind != NodeKind::Instance {
            continue;
        }
        let Some(comp_id) = &inst.component_id else {
            continue;
        };
        let raw = comp_id.as_str();
        let uses_external_alias = raw
            .split_once("::")
            .or_else(|| raw.split_once('.'))
            .is_some_and(|(alias, _)| imported_external_aliases.contains(alias));
        if uses_external_alias {
            continue;
        }
        let in_extracted = extracted_nodes.values().any(|n| {
            matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet)
                && (n.id.as_str() == raw
                    || n.name == raw
                    || n.source_id.as_ref().map(SourceId::as_str) == Some(raw))
        });
        if in_extracted {
            continue;
        }
        let remaining_local_comp = owner_module.document.nodes.iter().any(|(id, n)| {
            !extracted_nodes.contains_key(id)
                && matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet)
                && (n.id.as_str() == raw
                    || n.name == raw
                    || n.source_id.as_ref().map(SourceId::as_str) == Some(raw))
        });
        if remaining_local_comp {
            return Err(DesignError::Validation(format!(
                "cannot extract `{extracted_root_id}`: instance `{}` references local component `{comp_id}` in `{owner_rel_path}` which cannot be imported without violating module DAG/acyclicity",
                inst.id
            )));
        }
    }

    if owner_module.document.collections.is_empty() && owner_module.document.styles.is_empty() {
        return Ok(());
    }

    let mut local_collections: BTreeSet<&str> = BTreeSet::new();
    let mut local_vars: BTreeSet<&str> = BTreeSet::new();
    for (col_key, col) in &owner_module.document.collections {
        local_collections.insert(col_key.as_str());
        if !col.name.is_empty() {
            local_collections.insert(col.name.as_str());
        }
        for (var_key, var_def) in &col.variables {
            local_vars.insert(var_key.as_str());
            if !var_def.name.is_empty() {
                local_vars.insert(var_def.name.as_str());
            }
        }
    }
    let mut local_styles: BTreeSet<&str> = BTreeSet::new();
    for (style_key, style) in &owner_module.document.styles {
        local_styles.insert(style_key.as_str());
        if !style.name.is_empty() {
            local_styles.insert(style.name.as_str());
        }
    }

    let is_local_token = |raw: &str| -> bool {
        let clean = raw.strip_prefix('$').unwrap_or(raw);
        if clean.is_empty() {
            return false;
        }
        if let Some((prefix, _)) = clean.split_once('.')
            && imported_external_aliases.contains(prefix)
        {
            return false;
        }
        if let Some((col_part, _)) = clean.split_once('.')
            && local_collections.contains(col_part)
        {
            return true;
        }
        local_vars.contains(clean)
    };
    let is_local_style = |raw: &str| -> bool {
        let clean = raw.strip_prefix('@').unwrap_or(raw);
        if clean.is_empty() {
            return false;
        }
        if let Some((prefix, _)) = clean.split_once('.')
            && imported_external_aliases.contains(prefix)
        {
            return false;
        }
        local_styles.contains(clean)
    };
    for node in extracted_nodes.values() {
        let mut uses_local_tok = false;
        visit_node_token_refs(node, &mut |raw| {
            if is_local_token(raw) {
                uses_local_tok = true;
            }
        });
        uses_local_tok = uses_local_tok
            || node
                .pinned_modes
                .keys()
                .any(|col| local_collections.contains(col.as_str()));
        let uses_local_style = node.style_refs.values().any(|s| is_local_style(s));
        if uses_local_tok || uses_local_style {
            return Err(DesignError::Validation(format!(
                "cannot extract `{extracted_root_id}`: node `{}` references local token or style defined in `{owner_rel_path}` which cannot be imported into `{target_kebab_path}`",
                node.id
            )));
        }
    }

    Ok(())
}

fn node_segment(node: &NodeRecord) -> &str {
    node.source_id
        .as_ref()
        .map(SourceId::as_str)
        .unwrap_or_else(|| node.id.as_str())
}

fn validate_enclosing_component_overrides(
    project: &SplitProject,
    owner_rel_path: &str,
    owner_module: &ParsedModule,
    root_node: &NodeRecord,
    descendant_ids: &BTreeSet<NodeId>,
) -> DesignResult<()> {
    let mut enclosing_comps: Vec<(&NodeRecord, String)> = Vec::new();
    let mut segments_up: Vec<&str> = vec![node_segment(root_node)];
    let mut visited_anc = BTreeSet::new();
    let mut cur = root_node.parent.as_ref();
    while let Some(parent_id) = cur {
        if !visited_anc.insert(parent_id) {
            break;
        }
        let Some(parent_node) = owner_module.document.nodes.get(parent_id) else {
            break;
        };
        if matches!(
            parent_node.kind,
            NodeKind::Component | NodeKind::ComponentSet
        ) {
            let rel_path = segments_up
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>()
                .join("/");
            enclosing_comps.push((parent_node, rel_path));
        } else {
            segments_up.push(node_segment(parent_node));
        }
        cur = parent_node.parent.as_ref();
    }

    if enclosing_comps.is_empty() {
        return Ok(());
    }

    let mut desc_rel_paths: BTreeMap<&NodeId, String> = BTreeMap::new();
    for desc_id in descendant_ids {
        let mut parts: Vec<&str> = Vec::new();
        let mut step = Some(desc_id);
        let mut seen = BTreeSet::new();
        while let Some(id) = step {
            if id == &root_node.id || !seen.insert(id) {
                break;
            }
            if let Some(node) = owner_module.document.nodes.get(id) {
                parts.push(node_segment(node));
                step = node.parent.as_ref();
            } else {
                break;
            }
        }
        parts.reverse();
        desc_rel_paths.insert(desc_id, parts.join("/"));
    }

    for (mod_path, module) in &project.modules {
        for inst in module.document.nodes.values() {
            if inst.kind != NodeKind::Instance || inst.instance_overrides.is_empty() {
                continue;
            }
            let Some(comp_ref) = &inst.component_id else {
                continue;
            };
            for (enclosing_comp, inst_rel_path) in &enclosing_comps {
                if !instance_targets_component(
                    comp_ref,
                    mod_path,
                    module,
                    owner_rel_path,
                    enclosing_comp,
                ) {
                    continue;
                }
                let root_prefix = format!("{inst_rel_path}/");
                for ov in &inst.instance_overrides {
                    if let Some(rest) = ov.target_path.strip_prefix(&root_prefix) {
                        if let Some((desc_id, desc_node)) = find_matching_descendant(
                            rest,
                            owner_module,
                            descendant_ids,
                            &desc_rel_paths,
                        ) && !is_override_value_eligible(desc_node, &ov.value)
                        {
                            return Err(DesignError::Validation(format!(
                                "cannot extract `{}`: instance `{}` in `{mod_path}` has non-overridable override on descendant `{desc_id}` (`{}`)",
                                root_node.id, inst.id, ov.target_path
                            )));
                        }
                        continue;
                    }

                    if matches_root_target(&ov.target_path, inst_rel_path, root_node) {
                        if matches!(
                            ov.value,
                            OverrideValue::Text(_)
                                | OverrideValue::Icon(_)
                                | OverrideValue::ImageAsset(_)
                        ) {
                            return Err(DesignError::Validation(format!(
                                "cannot extract `{}`: instance `{}` in `{mod_path}` has non-overridable content override on extracted root (`{}`)",
                                root_node.id, inst.id, ov.target_path
                            )));
                        }
                        continue;
                    }

                    if let Some((desc_id, _)) = find_matching_descendant(
                        &ov.target_path,
                        owner_module,
                        descendant_ids,
                        &desc_rel_paths,
                    ) {
                        return Err(DesignError::Validation(format!(
                            "cannot extract `{}`: instance `{}` in `{mod_path}` overrides descendant `{desc_id}` via unqualified target_path `{}` (must be path-qualified with `{root_prefix}...`)",
                            root_node.id, inst.id, ov.target_path
                        )));
                    }
                }
            }
        }
    }

    Ok(())
}

fn instance_targets_component(
    comp_ref: &NodeId,
    inst_mod_path: &str,
    inst_module: &ParsedModule,
    owner_rel_path: &str,
    enclosing_comp: &NodeRecord,
) -> bool {
    let raw = comp_ref.as_str();
    if raw == enclosing_comp.id.as_str()
        || enclosing_comp.source_id.as_ref().map(SourceId::as_str) == Some(raw)
        || (inst_mod_path == owner_rel_path && raw == enclosing_comp.name)
    {
        return true;
    }
    let qualified = raw.split_once("::").or_else(|| raw.split_once('.'));
    if let Some((alias, sym)) = qualified
        && inst_module
            .uses
            .iter()
            .any(|u| u.alias == alias && u.module_path == owner_rel_path)
    {
        return sym == enclosing_comp.id.as_str()
            || sym == enclosing_comp.name
            || enclosing_comp.source_id.as_ref().map(SourceId::as_str) == Some(sym);
    }
    false
}

fn matches_root_target(target_path: &str, inst_rel_path: &str, root_node: &NodeRecord) -> bool {
    target_path == inst_rel_path
        || (!target_path.contains('/')
            && (target_path == node_segment(root_node)
                || target_path == root_node.id.as_str()
                || root_node.source_id.as_ref().map(SourceId::as_str) == Some(target_path)))
}

fn find_matching_descendant<'a>(
    target: &str,
    owner_module: &'a ParsedModule,
    descendant_ids: &BTreeSet<NodeId>,
    desc_rel_paths: &BTreeMap<&NodeId, String>,
) -> Option<(&'a NodeId, &'a NodeRecord)> {
    let last_seg = target.rsplit('/').next().unwrap_or(target);
    for desc_id in descendant_ids {
        let Some((key, desc_node)) = owner_module.document.nodes.get_key_value(desc_id) else {
            continue;
        };
        if desc_rel_paths.get(desc_id).map(String::as_str) == Some(target) {
            return Some((key, desc_node));
        }
        let seg = node_segment(desc_node);
        let id_str = desc_node.id.as_str();
        let sid_str = desc_node.source_id.as_ref().map(SourceId::as_str);
        if (!target.contains('/') && (target == seg || target == id_str || sid_str == Some(target)))
            || (target.contains('/')
                && (last_seg == seg || last_seg == id_str || sid_str == Some(last_seg)))
        {
            return Some((key, desc_node));
        }
    }
    None
}

fn is_override_value_eligible(node: &NodeRecord, value: &OverrideValue) -> bool {
    match value {
        OverrideValue::Text(_) => matches!(node.kind, NodeKind::Text | NodeKind::TextPath),
        OverrideValue::Icon(_) => node.kind == NodeKind::Icon,
        OverrideValue::ImageAsset(_) => node.kind == NodeKind::Image,
        OverrideValue::Visible(_) | OverrideValue::Fills(_) => true,
        OverrideValue::Property(_) => matches!(
            node.kind,
            NodeKind::Instance | NodeKind::Component | NodeKind::ComponentSet
        ),
    }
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

fn collect_project_ids(project: &SplitProject) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for module in project.modules.values() {
        for (id, node) in &module.document.nodes {
            ids.insert(id.as_str().to_owned());
            if let Some(sid) = &node.source_id {
                ids.insert(sid.as_str().to_owned());
            }
        }
    }
    ids
}

fn visit_paint_token_refs(paint: &Paint, f: &mut impl FnMut(&str)) {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => f(tok),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &stop.token_ref {
                    f(tok);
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

fn visit_node_token_refs(node: &NodeRecord, f: &mut impl FnMut(&str)) {
    for val in node.variable_bindings.fields.values() {
        f(val);
    }
    for paint in &node.fills {
        visit_paint_token_refs(paint, f);
    }
    for stroke in &node.strokes {
        visit_paint_token_refs(&stroke.paint, f);
    }
    if let Some(text) = &node.text {
        if let Some(tok) = &text.default_style.color_token {
            f(tok);
        }
        for run in &text.runs {
            if let Some(tok) = &run.style.color_token {
                f(tok);
            }
        }
    }
    for ov in &node.instance_overrides {
        if let OverrideValue::Fills(paints) = &ov.value {
            for paint in paints {
                visit_paint_token_refs(paint, f);
            }
        }
    }
}

fn classify_validated_module_path(node_id: &NodeId, rel_path: &str) -> DesignResult<ModuleKind> {
    if !rel_path.ends_with(".akdesign") {
        return Err(DesignError::Validation(format!(
            "cannot extract `{node_id}`: module path `{rel_path}` must end with `.akdesign`"
        )));
    }
    classify_module_path(rel_path, false).map_err(|err| {
        DesignError::Validation(format!(
            "cannot extract `{node_id}`: invalid module path `{rel_path}`: {err}"
        ))
    })
}

fn validate_extraction_dag_edge(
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

fn validate_use_aliases(module_path: &str, uses: &[UseDecl]) -> DesignResult<()> {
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

fn collect_and_validate_extracted_uses(
    project: &SplitProject,
    node_id: &NodeId,
    owner_rel_path: &str,
    owner_module: &ParsedModule,
    extracted_nodes: &BTreeMap<NodeId, NodeRecord>,
    target_kebab_path: &str,
) -> DesignResult<Vec<UseDecl>> {
    let owner_aliases: BTreeSet<&str> =
        owner_module.uses.iter().map(|u| u.alias.as_str()).collect();
    let mut needs_unqualified_tokens = false;
    let mut referenced_aliases: BTreeSet<&str> = BTreeSet::new();
    let mut referenced_comp_ids: BTreeSet<&NodeId> = BTreeSet::new();

    for node in extracted_nodes.values() {
        if node.kind == NodeKind::Instance
            && let Some(comp_id) = &node.component_id
        {
            referenced_comp_ids.insert(comp_id);
            let qualified = comp_id
                .as_str()
                .split_once("::")
                .or_else(|| comp_id.as_str().split_once('.'));
            if let Some((alias, _)) = qualified
                && let Some(&owner_alias) = owner_aliases.get(alias)
            {
                referenced_aliases.insert(owner_alias);
            }
        }
        visit_node_token_refs(node, &mut |raw| {
            let clean = raw.strip_prefix('$').unwrap_or(raw);
            if clean.is_empty() {
                return;
            }
            if let Some((prefix, _)) = clean.split_once('.')
                && let Some(&owner_alias) = owner_aliases.get(prefix)
            {
                referenced_aliases.insert(owner_alias);
            } else {
                needs_unqualified_tokens = true;
            }
        });
        for style_ref in node.style_refs.values() {
            let clean = style_ref.strip_prefix('@').unwrap_or(style_ref.as_str());
            if clean.is_empty() {
                continue;
            }
            if let Some((prefix, _)) = clean.split_once('.')
                && let Some(&owner_alias) = owner_aliases.get(prefix)
            {
                referenced_aliases.insert(owner_alias);
            } else {
                needs_unqualified_tokens = true;
            }
        }
        if !node.pinned_modes.is_empty() {
            needs_unqualified_tokens = true;
        }
    }

    let mut out = Vec::new();
    let mut selected_aliases = BTreeSet::new();
    let mut selected_paths = BTreeSet::new();

    for decl in &owner_module.uses {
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
        if (alias_used || direct_target_used) && selected_aliases.insert(decl.alias.as_str()) {
            selected_paths.insert(decl.module_path.as_str());
            out.push(decl.clone());
        }
    }

    if needs_unqualified_tokens {
        for decl in &owner_module.uses {
            let is_token_use = decl.module_path.starts_with("tokens/") || decl.alias == "tokens";
            if is_token_use
                && !selected_paths.contains(decl.module_path.as_str())
                && selected_aliases.insert(decl.alias.as_str())
            {
                selected_paths.insert(decl.module_path.as_str());
                out.push(decl.clone());
            }
        }
    }

    out.sort_by(|a, b| {
        a.module_path
            .cmp(&b.module_path)
            .then_with(|| a.alias.cmp(&b.alias))
    });

    for decl in &out {
        let path_kind = classify_validated_module_path(node_id, &decl.module_path)?;
        validate_extraction_dag_edge(
            node_id,
            ModuleKind::Component,
            path_kind,
            target_kebab_path,
            &decl.module_path,
        )?;
        if let Some(target_mod) = project.modules.get(&decl.module_path)
            && target_mod.kind != ModuleKind::SingleFile
            && target_mod.kind != path_kind
        {
            validate_extraction_dag_edge(
                node_id,
                ModuleKind::Component,
                target_mod.kind,
                target_kebab_path,
                &decl.module_path,
            )?;
        }
    }

    validate_use_aliases(target_kebab_path, &out)?;
    validate_no_import_cycle(project, node_id, owner_rel_path, target_kebab_path, &out)?;

    Ok(out)
}

fn validate_no_import_cycle<'a>(
    project: &'a SplitProject,
    node_id: &NodeId,
    owner_rel_path: &'a str,
    target_kebab_path: &'a str,
    extracted_uses: &'a [UseDecl],
) -> DesignResult<()> {
    let mut visited: BTreeSet<&'a str> = BTreeSet::new();
    let mut stack: Vec<&'a str> = vec![owner_rel_path, target_kebab_path];
    for decl in extracted_uses {
        let dep = decl.module_path.as_str();
        if dep == owner_rel_path || dep == target_kebab_path {
            stack.push(dep);
            return Err(DesignError::Validation(format!(
                "cannot extract `{node_id}`: extracting to `{target_kebab_path}` would introduce a module import cycle: {}",
                stack.join(" -> ")
            )));
        }
        if dfs_finds_cycle_target(
            project,
            dep,
            owner_rel_path,
            target_kebab_path,
            &mut visited,
            &mut stack,
        ) {
            return Err(DesignError::Validation(format!(
                "cannot extract `{node_id}`: extracting to `{target_kebab_path}` would introduce a module import cycle: {}",
                stack.join(" -> ")
            )));
        }
    }
    Ok(())
}

fn dfs_finds_cycle_target<'a>(
    project: &'a SplitProject,
    current: &'a str,
    owner_rel_path: &'a str,
    target_kebab_path: &'a str,
    visited: &mut BTreeSet<&'a str>,
    stack: &mut Vec<&'a str>,
) -> bool {
    if !visited.insert(current) {
        return false;
    }
    stack.push(current);
    if let Some(module) = project.modules.get(current) {
        for decl in &module.uses {
            let next = decl.module_path.as_str();
            if next == owner_rel_path || next == target_kebab_path {
                stack.push(next);
                return true;
            }
            if dfs_finds_cycle_target(
                project,
                next,
                owner_rel_path,
                target_kebab_path,
                visited,
                stack,
            ) {
                return true;
            }
        }
    }
    stack.pop();
    false
}
