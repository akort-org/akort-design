use std::collections::{BTreeMap, BTreeSet};

use super::{classify_validated_module_path, validate_extraction_dag_edge, validate_use_aliases};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind, ParsedModule,
    SourceId, SplitProject, UseDecl,
};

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

pub(super) fn validate_enclosing_component_overrides(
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
                    if ov.target_path.starts_with("@prop:") {
                        continue;
                    }
                    let (node_target, is_prop_target) = match ov.target_path.rsplit_once("/@prop:")
                    {
                        Some((prefix, _)) => (prefix, true),
                        None => (ov.target_path.as_str(), false),
                    };

                    if let Some(rest) = node_target.strip_prefix(&root_prefix) {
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

                    if matches_root_target(node_target, inst_rel_path, root_node) {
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
        if let OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) = &ov.value {
            for paint in paints {
                visit_paint_token_refs(paint, f);
            }
        }
    }
}

pub(super) fn collect_and_validate_extracted_uses(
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
