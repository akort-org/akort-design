use std::collections::{BTreeMap, BTreeSet};

use super::{classify_validated_module_path, validate_extraction_dag_edge, validate_use_aliases};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, ParsedModule, SourceId, UseDecl,
    local_id, split_scoped_id,
};
use crate::split_io::token_refs::node_token_refs;
use crate::vcs::token_refs::ref_base;

pub(super) fn validate_no_unresolved_local_dependencies(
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
        for comp_id in instance_component_refs(inst) {
            let raw = comp_id.as_str();
            let uses_external_alias = raw
                .split_once("::")
                .or_else(|| raw.split_once('.'))
                .is_some_and(|(alias, _)| imported_external_aliases.contains(alias));
            if uses_external_alias {
                continue;
            }
            if split_scoped_id(raw).is_some_and(|(_, path)| path != owner_rel_path) {
                continue;
            }
            let matches_local_comp = |n: &NodeRecord| {
                matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet)
                    && (n.id.as_str() == raw
                        || local_id(&n.id).as_ref() == raw
                        || n.name == raw
                        || n.source_id.as_ref().map(SourceId::as_str) == Some(raw))
            };
            let in_extracted = extracted_nodes.values().any(matches_local_comp);
            if in_extracted {
                continue;
            }
            let remaining_local_comp = owner_module
                .document
                .nodes
                .iter()
                .any(|(id, n)| !extracted_nodes.contains_key(id) && matches_local_comp(n));
            if remaining_local_comp {
                return Err(DesignError::Validation(format!(
                    "cannot extract `{extracted_root_id}`: instance `{}` references local component `{comp_id}` in `{owner_rel_path}` which cannot be imported without violating module DAG/acyclicity",
                    inst.id
                )));
            }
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
        let clean = ref_base(raw.strip_prefix('$').unwrap_or(raw));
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
        let uses_local_tok = node_token_refs(node).into_iter().any(is_local_token)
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

struct DescRelPaths {
    by_id: String,
    by_source: String,
}

pub(super) fn validate_enclosing_component_overrides(
    modules: &BTreeMap<String, ParsedModule>,
    owner_rel_path: &str,
    owner_module: &ParsedModule,
    root_node: &NodeRecord,
    descendant_ids: &BTreeSet<NodeId>,
) -> DesignResult<()> {
    let mut enclosing_comps: Vec<(&NodeRecord, String, String)> = Vec::new();
    let mut id_segments_up: Vec<&str> = vec![root_node.id.as_str()];
    let mut src_segments_up: Vec<&str> = vec![node_segment(root_node)];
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
            let id_rel = id_segments_up
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>()
                .join("/");
            let src_rel = src_segments_up
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>()
                .join("/");
            enclosing_comps.push((parent_node, id_rel, src_rel));
        } else {
            id_segments_up.push(parent_node.id.as_str());
            src_segments_up.push(node_segment(parent_node));
        }
        cur = parent_node.parent.as_ref();
    }

    if enclosing_comps.is_empty() {
        return Ok(());
    }

    let mut desc_rel_paths: BTreeMap<&NodeId, DescRelPaths> = BTreeMap::new();
    for desc_id in descendant_ids {
        let mut id_parts: Vec<&str> = Vec::new();
        let mut src_parts: Vec<&str> = Vec::new();
        let mut step = Some(desc_id);
        let mut seen = BTreeSet::new();
        while let Some(id) = step {
            if id == &root_node.id || !seen.insert(id) {
                break;
            }
            if let Some(node) = owner_module.document.nodes.get(id) {
                id_parts.push(node.id.as_str());
                src_parts.push(node_segment(node));
                step = node.parent.as_ref();
            } else {
                break;
            }
        }
        id_parts.reverse();
        src_parts.reverse();
        desc_rel_paths.insert(
            desc_id,
            DescRelPaths {
                by_id: id_parts.join("/"),
                by_source: src_parts.join("/"),
            },
        );
    }

    for (mod_path, module) in modules {
        for inst in module.document.nodes.values() {
            if inst.kind != NodeKind::Instance || inst.instance_overrides.is_empty() {
                continue;
            }
            let Some(comp_ref) = &inst.component_id else {
                continue;
            };
            for (enclosing_comp, id_rel_path, src_rel_path) in &enclosing_comps {
                if !instance_targets_component(
                    comp_ref,
                    mod_path,
                    module,
                    owner_rel_path,
                    enclosing_comp,
                ) {
                    continue;
                }
                let id_root_prefix = format!("{id_rel_path}/");
                let src_root_prefix = format!("{src_rel_path}/");
                for ov in &inst.instance_overrides {
                    if ov.target_path.starts_with("@prop:") {
                        continue;
                    }
                    let (node_target, is_prop_target) = match ov.target_path.rsplit_once("/@prop:")
                    {
                        Some((prefix, _)) => (prefix, true),
                        None => (ov.target_path.as_str(), false),
                    };

                    if let Some(rest) = node_target
                        .strip_prefix(&id_root_prefix)
                        .or_else(|| node_target.strip_prefix(&src_root_prefix))
                    {
                        if let Some((desc_id, desc_node)) = find_matching_descendant(
                            rest,
                            owner_module,
                            descendant_ids,
                            &desc_rel_paths,
                        ) {
                            let eligible = if is_prop_target {
                                matches!(
                                    desc_node.kind,
                                    NodeKind::Instance
                                        | NodeKind::Component
                                        | NodeKind::ComponentSet
                                )
                            } else {
                                is_override_value_eligible(desc_node, &ov.value)
                            };
                            if !eligible {
                                return Err(DesignError::Validation(format!(
                                    "cannot extract `{}`: instance `{}` in `{mod_path}` has non-overridable override on descendant `{desc_id}` (`{}`)",
                                    root_node.id, inst.id, ov.target_path
                                )));
                            }
                        }
                        continue;
                    }

                    if matches_root_target(node_target, id_rel_path, src_rel_path, root_node) {
                        if !is_prop_target
                            && matches!(
                                ov.value,
                                OverrideValue::Text(_)
                                    | OverrideValue::Icon(_)
                                    | OverrideValue::ImageAsset(_)
                            )
                        {
                            return Err(DesignError::Validation(format!(
                                "cannot extract `{}`: instance `{}` in `{mod_path}` has non-overridable content override on extracted root (`{}`)",
                                root_node.id, inst.id, ov.target_path
                            )));
                        }
                        continue;
                    }

                    if let Some((desc_id, _)) = find_matching_descendant(
                        node_target,
                        owner_module,
                        descendant_ids,
                        &desc_rel_paths,
                    ) {
                        return Err(DesignError::Validation(format!(
                            "cannot extract `{}`: instance `{}` in `{mod_path}` overrides descendant `{desc_id}` via unqualified target_path `{}` (must be path-qualified with `{src_root_prefix}...`)",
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
    if raw == enclosing_comp.id.as_str() {
        return true;
    }
    if inst_mod_path == owner_rel_path
        && split_scoped_id(raw).is_none()
        && (raw == enclosing_comp.name
            || local_id(&enclosing_comp.id).as_ref() == raw
            || enclosing_comp.source_id.as_ref().map(SourceId::as_str) == Some(raw))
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
            || local_id(&enclosing_comp.id).as_ref() == sym
            || enclosing_comp.source_id.as_ref().map(SourceId::as_str) == Some(sym);
    }
    false
}

fn matches_root_target(
    target_path: &str,
    id_rel_path: &str,
    src_rel_path: &str,
    root_node: &NodeRecord,
) -> bool {
    target_path == id_rel_path
        || target_path == src_rel_path
        || (!target_path.contains('/')
            && (target_path == node_segment(root_node)
                || target_path == root_node.id.as_str()
                || local_id(&root_node.id).as_ref() == target_path
                || root_node.source_id.as_ref().map(SourceId::as_str) == Some(target_path)))
}

fn find_matching_descendant<'a>(
    target: &str,
    owner_module: &'a ParsedModule,
    descendant_ids: &BTreeSet<NodeId>,
    desc_rel_paths: &BTreeMap<&NodeId, DescRelPaths>,
) -> Option<(&'a NodeId, &'a NodeRecord)> {
    let last_seg = target.rsplit('/').next().unwrap_or(target);
    for desc_id in descendant_ids {
        let Some((key, desc_node)) = owner_module.document.nodes.get_key_value(desc_id) else {
            continue;
        };
        if let Some(paths) = desc_rel_paths.get(desc_id)
            && (paths.by_id == target || paths.by_source == target)
        {
            return Some((key, desc_node));
        }
        let seg = node_segment(desc_node);
        let id_str = desc_node.id.as_str();
        let local = local_id(&desc_node.id);
        let sid_str = desc_node.source_id.as_ref().map(SourceId::as_str);
        if (!target.contains('/')
            && (target == seg
                || target == id_str
                || local.as_ref() == target
                || sid_str == Some(target)))
            || (target.contains('/')
                && (last_seg == seg
                    || last_seg == id_str
                    || local.as_ref() == last_seg
                    || sid_str == Some(last_seg)))
        {
            return Some((key, desc_node));
        }
    }
    None
}

fn instance_component_refs(node: &NodeRecord) -> impl Iterator<Item = &NodeId> {
    node.component_id
        .iter()
        .chain(
            node.instance_overrides
                .iter()
                .filter_map(|ov| match &ov.value {
                    OverrideValue::ComponentSwap(comp_id) => Some(comp_id),
                    _ => None,
                }),
        )
}

fn is_override_value_eligible(node: &NodeRecord, value: &OverrideValue) -> bool {
    match value {
        OverrideValue::Text(_) => matches!(node.kind, NodeKind::Text | NodeKind::TextPath),
        OverrideValue::Icon(_) => node.kind == NodeKind::Icon,
        OverrideValue::ImageAsset(_) => node.kind == NodeKind::Image,
        OverrideValue::Visible(_)
        | OverrideValue::Fills(_)
        | OverrideValue::StrokePaints(_)
        | OverrideValue::Opacity(_)
        | OverrideValue::Size { .. }
        | OverrideValue::Layer(_) => true,
        OverrideValue::Property(_) | OverrideValue::ComponentSwap(_) => matches!(
            node.kind,
            NodeKind::Instance | NodeKind::Component | NodeKind::ComponentSet
        ),
    }
}

pub(super) fn collect_and_validate_extracted_uses(
    modules: &BTreeMap<String, ParsedModule>,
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
        if node.kind == NodeKind::Instance {
            for comp_id in instance_component_refs(node) {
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
        }
        for raw in node_token_refs(node) {
            let clean = ref_base(raw.strip_prefix('$').unwrap_or(raw));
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

    let mut source_id_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for module in modules.values() {
        for node in module.document.nodes.values() {
            if let Some(sid) = &node.source_id {
                *source_id_counts.entry(sid.as_str()).or_insert(0) += 1;
            }
        }
    }

    let mut out = Vec::new();
    let mut selected_aliases = BTreeSet::new();
    let mut selected_paths = BTreeSet::new();

    for decl in &owner_module.uses {
        let alias_used = referenced_aliases.contains(decl.alias.as_str());
        let direct_target_used = modules.get(&decl.module_path).is_some_and(|target| {
            referenced_comp_ids.iter().any(|comp_id| {
                if target.document.nodes.contains_key(*comp_id) {
                    return true;
                }
                let raw = comp_id.as_str();
                let is_qualified = raw
                    .split_once("::")
                    .or_else(|| raw.split_once('.'))
                    .is_some_and(|(alias, _)| owner_aliases.contains(alias));
                !is_qualified
                    && split_scoped_id(raw).is_none()
                    && source_id_counts.get(raw).copied() == Some(1)
                    && target
                        .document
                        .nodes
                        .values()
                        .any(|n| n.source_id.as_ref().map(SourceId::as_str) == Some(raw))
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
        if let Some(target_mod) = modules.get(&decl.module_path)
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
    validate_no_import_cycle(modules, node_id, owner_rel_path, target_kebab_path, &out)?;

    Ok(out)
}

fn validate_no_import_cycle<'a>(
    modules: &'a BTreeMap<String, ParsedModule>,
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
            modules,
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
    modules: &'a BTreeMap<String, ParsedModule>,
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
    if let Some(module) = modules.get(current) {
        for decl in &module.uses {
            let next = decl.module_path.as_str();
            if next == owner_rel_path || next == target_kebab_path {
                stack.push(next);
                return true;
            }
            if dfs_finds_cycle_target(
                modules,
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
