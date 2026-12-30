//! Reference rewriting for file-scoped node ids across modules and project manifests.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::DesignResult;
use crate::ir::{
    ComponentPropType, LayerVisualOverride, LinkTarget, NodeId, NodeKind, NodeRecord,
    OverrideValue, PATTERN_SOURCE, Paint, PaintKind, ParsedModule, ProjectManifest, PropertyValue,
    SlotDecl, SlotFill, SourceId, TextLink, VisualField, is_file_reference, split_address,
    split_scoped_id,
};
use crate::linker::graph::is_synthetic_default_page;

use super::{ScopeIndex, ambiguous_ref_error};

pub(super) fn has_resolvable_address(index: &ScopeIndex<'_>, manifest: &ProjectManifest) -> bool {
    if manifest
        .pages
        .iter()
        .any(|entry| index.is_known_address(entry))
    {
        return true;
    }
    if manifest.page_root_order.iter().any(|(k, list)| {
        index.is_known_address(k) || list.iter().any(|item| index.is_known_address(item))
    }) {
        return true;
    }
    if manifest.child_order.iter().any(|(k, list)| {
        index.is_known_address(k) || list.iter().any(|item| index.is_known_address(item))
    }) {
        return true;
    }
    for parsed in index.modules.values() {
        if parsed.document.pages.iter().any(|page| {
            page.root_children
                .iter()
                .any(|id| index.is_known_address(id.as_str()))
        }) {
            return true;
        }
        if parsed
            .document
            .code_connect
            .iter()
            .any(|(k, entry)| index.is_known_address(k) || index.is_known_address(&entry.node_id))
        {
            return true;
        }
        for style in parsed.document.styles.values() {
            if paints_have_address(&style.paints, index) {
                return true;
            }
            if let Some(ts) = &style.text_style
                && let Some(TextLink {
                    target: LinkTarget::Node(id),
                    ..
                }) = &ts.link
                && index.is_known_address(id.as_str())
            {
                return true;
            }
        }
        for node in parsed.document.nodes.values() {
            if node
                .link_nodes()
                .any(|id| index.is_known_address(id.as_str()))
            {
                return true;
            }
            if paints_have_address(&node.fills, index)
                || node
                    .strokes
                    .iter()
                    .any(|s| paint_has_address(&s.paint, index))
            {
                return true;
            }
            for ov in &node.instance_overrides {
                match &ov.value {
                    OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints)
                        if paints_have_address(paints, index) =>
                    {
                        return true;
                    }
                    OverrideValue::Layer(layer) => {
                        if let Some(visual) = &layer.visual
                            && visual.fields().iter().any(|field| match field {
                                VisualField::SlotContent(id) => index.is_known_address(id),
                                _ => false,
                            })
                        {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

fn paints_have_address(paints: &[Paint], index: &ScopeIndex<'_>) -> bool {
    paints.iter().any(|paint| paint_has_address(paint, index))
}

fn paint_has_address(paint: &Paint, index: &ScopeIndex<'_>) -> bool {
    if let PaintKind::Pattern { raw } = &paint.kind
        && let Some(PropertyValue::Object(fields)) = &raw.metadata
        && let Some(PropertyValue::String(source)) = fields.get(PATTERN_SOURCE)
    {
        return index.is_known_address(source);
    }
    false
}

pub(super) fn rewrite_module(
    rel_path: &str,
    module: &mut ParsedModule,
    index: &ScopeIndex<'_>,
) -> DesignResult<()> {
    let rename_own = |id: &NodeId| index.final_id(rel_path, id.as_str());

    let synthetic_flags: Vec<bool> = module
        .document
        .pages
        .iter()
        .map(|page| is_synthetic_default_page(module, page))
        .collect();
    for (page, is_synthetic) in module.document.pages.iter_mut().zip(synthetic_flags) {
        if !is_synthetic {
            page.id = rename_own(&page.id);
        }
        for root_id in &mut page.root_children {
            *root_id =
                resolve_general_ref(root_id.as_str(), Some(rel_path), "page root child", index)?;
        }
    }

    let old_spans = std::mem::take(&mut module.spans);
    module.spans = old_spans
        .into_iter()
        .map(|(k, v)| (rename_own(&k), v))
        .collect();

    let old_slots = std::mem::take(&mut module.slots);
    module.slots = old_slots
        .into_iter()
        .map(|(owner, decls)| {
            let decls = decls
                .into_iter()
                .map(|decl| SlotDecl {
                    name: decl.name,
                    default_children: decl.default_children.iter().map(rename_own).collect(),
                })
                .collect();
            (rename_own(&owner), decls)
        })
        .collect();

    let old_slot_fills = std::mem::take(&mut module.slot_fills);
    module.slot_fills = old_slot_fills
        .into_iter()
        .map(|(inst, fills)| {
            let fills = fills
                .into_iter()
                .map(|fill| SlotFill {
                    slot_name: fill.slot_name,
                    children: fill.children.iter().map(rename_own).collect(),
                })
                .collect();
            (rename_own(&inst), fills)
        })
        .collect();

    for made_id in &mut module.made_ids {
        *made_id = rename_own(made_id);
    }

    for style in module.document.styles.values_mut() {
        rewrite_paints_pattern_sources(&mut style.paints, rel_path, index)?;
        if let Some(ts) = &mut style.text_style
            && let Some(TextLink {
                target: LinkTarget::Node(id),
                ..
            }) = &mut ts.link
        {
            *id = resolve_general_ref(id.as_str(), Some(rel_path), "text link target", index)?;
        }
    }

    let old_cc = std::mem::take(&mut module.document.code_connect);
    let mut new_cc = BTreeMap::new();
    for (old_k, mut entry) in old_cc {
        let old_node_id = entry.node_id.clone();
        let new_node_id =
            resolve_general_ref(&old_node_id, Some(rel_path), "code-connect target", index)?;
        entry.node_id = new_node_id.0.clone();
        let new_k = if old_k == old_node_id {
            new_node_id.0
        } else {
            resolve_general_ref(&old_k, Some(rel_path), "code-connect key", index)?.0
        };
        new_cc.insert(new_k, entry);
    }
    module.document.code_connect = new_cc;

    let orig_module = index.modules.get(rel_path).copied();
    let old_nodes = std::mem::take(&mut module.document.nodes);
    let mut new_nodes = BTreeMap::new();
    for (old_key, mut node) in old_nodes {
        let orig_node = orig_module.and_then(|m| m.document.nodes.get(&old_key));
        let new_key = rename_own(&old_key);
        node.id = new_key.clone();
        if let Some(parent) = &mut node.parent {
            *parent = rename_own(parent);
        }
        for child in &mut node.children {
            *child = rename_own(child);
        }

        rewrite_paints_pattern_sources(&mut node.fills, rel_path, index)?;
        for stroke in &mut node.strokes {
            rewrite_paint_pattern_source(&mut stroke.paint, rel_path, index)?;
        }
        for target in node.link_nodes_mut() {
            *target =
                resolve_general_ref(target.as_str(), Some(rel_path), "text link target", index)?;
        }
        for def in node.component_props.values_mut() {
            if matches!(def.prop_type, ComponentPropType::InstanceSwap)
                && let PropertyValue::String(raw) = &mut def.default_value
                && !raw.is_empty()
            {
                *raw = rewrite_component_ref(raw, rel_path, index).0;
            }
        }

        let inst_ctx = orig_node
            .filter(|n| n.kind == NodeKind::Instance)
            .and_then(|n| InstanceOverrideContext::build(n, rel_path, index));
        for ov in &mut node.instance_overrides {
            if let Some(ctx) = &inst_ctx {
                ov.target_path = ctx.rewrite_target_path(&ov.target_path, &ov.value, index);
            }
            match &mut ov.value {
                OverrideValue::ComponentSwap(comp_id) => {
                    *comp_id = rewrite_component_ref(comp_id.as_str(), rel_path, index);
                }
                OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                    rewrite_paints_pattern_sources(paints, rel_path, index)?;
                }
                OverrideValue::Layer(layer) => {
                    if let Some(visual) = &mut layer.visual {
                        rewrite_visual_slot_content(visual, rel_path, index)?;
                    }
                }
                _ => {}
            }
        }

        if let Some(comp_id) = &mut node.component_id {
            *comp_id = rewrite_component_ref(comp_id.as_str(), rel_path, index);
        }

        new_nodes.insert(new_key, node);
    }
    module.document.nodes = new_nodes;

    Ok(())
}

pub(super) fn rewrite_manifest(
    manifest: &mut ProjectManifest,
    index: &ScopeIndex<'_>,
) -> DesignResult<()> {
    for entry in &mut manifest.pages {
        *entry = resolve_manifest_page_key(entry, "manifest page", index)?;
    }

    let old_page_order = std::mem::take(&mut manifest.page_root_order);
    let mut new_page_order = BTreeMap::new();
    for (key, items) in old_page_order {
        let new_key = resolve_manifest_page_key(&key, "manifest page_root_order key", index)?;
        let mut new_items = Vec::with_capacity(items.len());
        for item in items {
            new_items
                .push(resolve_general_ref(&item, None, "manifest page_root_order entry", index)?.0);
        }
        new_page_order.insert(new_key, new_items);
    }
    manifest.page_root_order = new_page_order;

    let old_child_order = std::mem::take(&mut manifest.child_order);
    let mut new_child_order = BTreeMap::new();
    for (parent_key, items) in old_child_order {
        let new_parent =
            resolve_general_ref(&parent_key, None, "manifest child_order parent", index)?.0;
        let mut new_items = Vec::with_capacity(items.len());
        for item in items {
            new_items
                .push(resolve_general_ref(&item, None, "manifest child_order entry", index)?.0);
        }
        new_child_order.insert(new_parent, new_items);
    }
    manifest.child_order = new_child_order;

    Ok(())
}

fn resolve_manifest_page_key(
    raw: &str,
    context: &str,
    index: &ScopeIndex<'_>,
) -> DesignResult<String> {
    if index.modules.contains_key(raw) || split_scoped_id(raw).is_some() {
        return Ok(raw.to_owned());
    }
    if let Some((path, local)) = split_address(raw) {
        return if index.declares_page(path, local) {
            Ok(index.final_id(path, local).0)
        } else {
            Ok(raw.to_owned())
        };
    }
    let Some(files) = index.page_declaring_files.get(raw) else {
        return Ok(raw.to_owned());
    };
    match files.as_slice() {
        [] => Ok(raw.to_owned()),
        [only] => Ok(index.final_id(only, raw).0),
        many => Err(ambiguous_ref_error(context, raw, None, many)),
    }
}

fn resolve_general_ref(
    raw: &str,
    own_file: Option<&str>,
    context: &str,
    index: &ScopeIndex<'_>,
) -> DesignResult<NodeId> {
    if split_scoped_id(raw).is_some() {
        return Ok(NodeId::new(raw));
    }
    if let Some((path, local)) = split_address(raw) {
        return if index.declares_id(path, local) {
            Ok(index.final_id(path, local))
        } else {
            Ok(NodeId::new(raw))
        };
    }
    if let Some(own) = own_file
        && index.declares_id(own, raw)
    {
        return Ok(index.final_id(own, raw));
    }
    let Some(files) = index.declaring_files.get(raw) else {
        return Ok(NodeId::new(raw));
    };
    match files.as_slice() {
        [] => Ok(NodeId::new(raw)),
        [only] => Ok(index.final_id(only, raw)),
        many => Err(ambiguous_ref_error(context, raw, own_file, many)),
    }
}

fn rewrite_paints_pattern_sources(
    paints: &mut [Paint],
    rel_path: &str,
    index: &ScopeIndex<'_>,
) -> DesignResult<()> {
    for paint in paints {
        rewrite_paint_pattern_source(paint, rel_path, index)?;
    }
    Ok(())
}

fn rewrite_paint_pattern_source(
    paint: &mut Paint,
    rel_path: &str,
    index: &ScopeIndex<'_>,
) -> DesignResult<()> {
    if let PaintKind::Pattern { raw } = &mut paint.kind
        && let Some(PropertyValue::Object(fields)) = &mut raw.metadata
        && let Some(PropertyValue::String(source)) = fields.get_mut(PATTERN_SOURCE)
    {
        *source = resolve_general_ref(source, Some(rel_path), "pattern source", index)?.0;
    }
    Ok(())
}

fn rewrite_visual_slot_content(
    visual: &mut LayerVisualOverride,
    rel_path: &str,
    index: &ScopeIndex<'_>,
) -> DesignResult<()> {
    let has_slot = visual
        .fields()
        .iter()
        .any(|field| matches!(field, VisualField::SlotContent(_)));
    if !has_slot {
        return Ok(());
    }
    let mut updated = Vec::with_capacity(visual.fields().len());
    for field in visual.fields() {
        match field {
            VisualField::SlotContent(id) => {
                let resolved = resolve_general_ref(id, Some(rel_path), "slot content", index)?;
                updated.push(VisualField::SlotContent(resolved.0.into_boxed_str()));
            }
            other => updated.push(other.clone()),
        }
    }
    *visual = LayerVisualOverride::new(updated);
    Ok(())
}

fn rewrite_component_ref(raw: &str, rel_path: &str, index: &ScopeIndex<'_>) -> NodeId {
    if split_scoped_id(raw).is_some() || is_file_reference(raw) {
        return NodeId::new(raw);
    }
    if raw.contains("::") {
        return NodeId::new(raw);
    }
    if let Some((prefix, _)) = raw.split_once('.')
        && index.has_alias(rel_path, prefix)
    {
        return NodeId::new(raw);
    }
    index.final_id(rel_path, raw)
}

struct InstanceOverrideContext<'a> {
    comp_mod: &'a str,
    comp_root: &'a NodeId,
    path_swaps: BTreeMap<String, (&'a str, &'a NodeId)>,
    prop_swaps: BTreeMap<String, (&'a str, &'a NodeId)>,
}

impl<'a> InstanceOverrideContext<'a> {
    fn build(inst: &NodeRecord, inst_mod: &'a str, index: &ScopeIndex<'a>) -> Option<Self> {
        let raw_comp = inst.component_id.as_ref()?.as_str();
        let (comp_mod, comp_root) = resolve_component_in_index(raw_comp, inst_mod, index)?;
        let mut path_swaps = BTreeMap::new();
        let mut prop_swaps = BTreeMap::new();
        for ov in &inst.instance_overrides {
            if let OverrideValue::ComponentSwap(swap_id) = &ov.value
                && let Some(target) = resolve_component_in_index(swap_id.as_str(), inst_mod, index)
            {
                if let Some(def_key) = ov.target_path.strip_prefix("@prop:") {
                    prop_swaps.insert(def_key.to_owned(), target);
                } else {
                    path_swaps.insert(ov.target_path.clone(), target);
                }
            }
        }
        Some(Self {
            comp_mod,
            comp_root,
            path_swaps,
            prop_swaps,
        })
    }

    fn rewrite_target_path(
        &self,
        target_path: &str,
        value: &OverrideValue,
        index: &ScopeIndex<'a>,
    ) -> String {
        if target_path.is_empty()
            || target_path.starts_with("__akort_")
            || target_path.starts_with("@prop:")
            || target_path.starts_with("slot:")
        {
            return target_path.to_owned();
        }
        let (node_path, prop_suffix) = match target_path.rsplit_once("/@prop:") {
            Some((prefix, prop)) => (prefix, Some(prop)),
            None => (target_path, None),
        };
        let segments: Vec<&str> = node_path.split('/').collect();
        let is_scalar_variant_prop = prop_suffix.is_none()
            && matches!(value, OverrideValue::Property(v) if !matches!(v, PropertyValue::Object(_)));
        if is_scalar_variant_prop && segments.len() <= 1 {
            return target_path.to_owned();
        }
        let rewrite_count = if is_scalar_variant_prop {
            segments.len() - 1
        } else {
            segments.len()
        };

        let mut cur_mod = self.comp_mod;
        let mut cur_root = self.comp_root;
        let mut at_component_root = true;
        let mut active_swaps = self.path_swaps.clone();
        let mut prefix_so_far = String::new();
        let mut out_segments: Vec<String> = Vec::with_capacity(segments.len());
        let mut stepped = true;

        for (idx, &seg) in segments.iter().enumerate() {
            if idx >= rewrite_count || !stepped || split_scoped_id(seg).is_some() {
                out_segments.push(seg.to_owned());
                continue;
            }
            if !prefix_so_far.is_empty() {
                prefix_so_far.push('/');
            }
            prefix_so_far.push_str(seg);

            let Some(matched_id) =
                find_target_in_subtree(index, cur_mod, cur_root, seg, at_component_root)
            else {
                out_segments.push(seg.to_owned());
                stepped = false;
                continue;
            };
            let rewritten = index
                .rename_in(cur_mod, matched_id.as_str())
                .map_or_else(|| seg.to_owned(), |id| id.0.clone());
            out_segments.push(rewritten);

            if idx + 1 >= rewrite_count {
                continue;
            }
            let Some(matched_node) = index
                .modules
                .get(cur_mod)
                .and_then(|m| m.document.nodes.get(matched_id))
            else {
                stepped = false;
                continue;
            };
            if matched_node.kind == NodeKind::Instance {
                for inner_ov in &matched_node.instance_overrides {
                    if let OverrideValue::ComponentSwap(swap_id) = &inner_ov.value
                        && !inner_ov.target_path.is_empty()
                        && !inner_ov.target_path.starts_with("@prop:")
                        && let Some(target) =
                            resolve_component_in_index(swap_id.as_str(), cur_mod, index)
                    {
                        let full = format!("{prefix_so_far}/{}", inner_ov.target_path);
                        active_swaps.entry(full).or_insert(target);
                    }
                }
                let swapped = active_swaps
                    .get(&prefix_so_far)
                    .copied()
                    .or_else(|| {
                        (idx == 0)
                            .then(|| active_swaps.get(matched_id.as_str()).copied())
                            .flatten()
                    })
                    .or_else(|| {
                        matched_node
                            .component_prop_refs
                            .get("OVERRIDDEN_SYMBOL_ID")
                            .and_then(|def| self.prop_swaps.get(def).copied())
                    });
                let next_target = swapped.or_else(|| {
                    matched_node
                        .component_id
                        .as_ref()
                        .and_then(|cid| resolve_component_in_index(cid.as_str(), cur_mod, index))
                });
                if let Some((next_mod, next_root)) = next_target {
                    cur_mod = next_mod;
                    cur_root = next_root;
                    at_component_root = true;
                } else {
                    stepped = false;
                }
            } else {
                cur_root = matched_id;
                at_component_root = false;
            }
        }

        let joined = out_segments.join("/");
        match prop_suffix {
            Some(prop) => format!("{joined}/@prop:{prop}"),
            None => joined,
        }
    }
}

fn resolve_component_in_index<'a>(
    raw_ref: &str,
    caller_path: &'a str,
    index: &ScopeIndex<'a>,
) -> Option<(&'a str, &'a NodeId)> {
    if is_file_reference(raw_ref) {
        return find_component_in_orig_module(index, caller_path, raw_ref)
            .map(|id| (caller_path, id));
    }
    if let Some((alias, target)) = raw_ref.split_once("::") {
        let target_path = index.alias_target(caller_path, alias)?;
        return find_component_in_orig_module(index, target_path, target)
            .map(|id| (target_path, id));
    }
    if let Some((prefix, target)) = raw_ref.split_once('.') {
        if let Some(target_path) = index.alias_target(caller_path, prefix) {
            return find_component_in_orig_module(index, target_path, target)
                .map(|id| (target_path, id));
        }
        return find_component_in_orig_module(index, caller_path, raw_ref)
            .map(|id| (caller_path, id));
    }
    find_component_in_orig_module(index, caller_path, raw_ref).map(|id| (caller_path, id))
}

fn find_component_in_orig_module<'a>(
    index: &ScopeIndex<'a>,
    target_path: &str,
    target: &str,
) -> Option<&'a NodeId> {
    let module = index.modules.get(target_path)?;
    let nodes = &module.document.nodes;
    let is_comp =
        |node: &NodeRecord| matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet);

    if let Some((key, node)) = nodes.get_key_value(&NodeId::new(target)) {
        return is_comp(node).then_some(key);
    }
    if let Some((key, node)) = nodes
        .iter()
        .find(|(_, n)| n.source_id.as_ref().map(SourceId::as_str) == Some(target))
    {
        return is_comp(node).then_some(key);
    }
    let mut comp_matches = nodes
        .iter()
        .filter(|(_, n)| n.name == target && is_comp(n))
        .map(|(k, _)| k);
    let first = comp_matches.next()?;
    comp_matches.next().is_none().then_some(first)
}

fn find_target_in_subtree<'a>(
    index: &ScopeIndex<'a>,
    mod_path: &str,
    root_id: &'a NodeId,
    seg: &str,
    include_root_and_enclosing_set: bool,
) -> Option<&'a NodeId> {
    let module = index.modules.get(mod_path)?;
    if let Some(found) =
        find_in_module_subtree(module, root_id, seg, include_root_and_enclosing_set)
    {
        return Some(found);
    }
    if include_root_and_enclosing_set
        && let Some(root_node) = module.document.nodes.get(root_id)
        && let Some(parent_id) = root_node.parent.as_ref()
        && let Some((set_key, set_node)) = module.document.nodes.get_key_value(parent_id)
        && set_node.kind == NodeKind::ComponentSet
    {
        return find_in_module_subtree(module, set_key, seg, true);
    }
    None
}

fn find_in_module_subtree<'a>(
    module: &'a ParsedModule,
    root_id: &'a NodeId,
    seg: &str,
    include_root: bool,
) -> Option<&'a NodeId> {
    let nodes = &module.document.nodes;
    let mut visited: BTreeSet<&'a NodeId> = BTreeSet::new();
    let mut queue: VecDeque<&'a NodeId> = VecDeque::new();

    if include_root {
        queue.push_back(root_id);
    } else {
        enqueue_children(module, root_id, &mut queue);
    }
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        let Some((key, node)) = nodes.get_key_value(id) else {
            continue;
        };
        if key.as_str() == seg || node.source_id.as_ref().map(SourceId::as_str) == Some(seg) {
            return Some(key);
        }
        enqueue_children(module, key, &mut queue);
    }
    None
}

fn enqueue_children<'a>(
    module: &'a ParsedModule,
    parent_id: &NodeId,
    queue: &mut VecDeque<&'a NodeId>,
) {
    if let Some(node) = module.document.nodes.get(parent_id) {
        for child in &node.children {
            queue.push_back(child);
        }
    }
    if let Some(decls) = module.slots.get(parent_id) {
        for decl in decls {
            for child in &decl.default_children {
                queue.push_back(child);
            }
        }
    }
}
