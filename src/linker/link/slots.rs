use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue, PropertyValue, SlotDecl,
    SourceSpan,
};
use crate::linker::graph::LoadedModule;
use crate::scene::tree::{SLOT_ANCHOR_OVERRIDE_PREFIX, slot_anchor_override};
use crate::scene::{is_valid_order_key, order_key_between, order_key_first};

use super::LinkerState;
use super::refs::{is_absent_component, resolve_component_target, rewrite_node_refs};

const EMPTY_SLOT_OVERRIDE_PREFIX: &str = "__akort_empty_slot__:";

impl LinkerState<'_> {
    pub(super) fn pack_primary_module(&mut self, rel_path: &str) -> DesignResult<()> {
        let Some(module) = self.graph.modules.get(rel_path) else {
            return Err(DesignError::Link(format!(
                "primary module `{rel_path}` missing from project graph"
            )));
        };
        let slot_fill_nodes: BTreeSet<&NodeId> = module
            .parsed
            .slot_fills
            .values()
            .flatten()
            .flat_map(|fill| fill.children.iter())
            .collect();

        let root_ids: Vec<NodeId> = module
            .parsed
            .document
            .nodes
            .values()
            .filter(|n| n.parent.is_none() && !slot_fill_nodes.contains(&n.id))
            .map(|n| n.id.clone())
            .collect();

        self.packed_modules.insert(rel_path.to_owned());
        for root_id in root_ids {
            self.pack_node_subtree(rel_path, &root_id)?;
        }
        Ok(())
    }

    pub(super) fn pack_component_target(
        &mut self,
        comp_module_path: &str,
        comp_root_id: &NodeId,
    ) -> DesignResult<()> {
        let key = (comp_module_path.to_owned(), comp_root_id.clone());
        if !self.packed_components.insert(key) {
            return Ok(());
        }
        let Some(comp_module) = self.graph.modules.get(comp_module_path) else {
            return Err(DesignError::Link(format!(
                "component module `{comp_module_path}` missing from project graph"
            )));
        };
        let Some(comp_node) = comp_module.parsed.document.nodes.get(comp_root_id) else {
            return Err(DesignError::Link(format!(
                "component `{comp_root_id}` missing from `{comp_module_path}`"
            )));
        };

        let pack_root = if let Some(parent_id) = &comp_node.parent
            && let Some(parent_node) = comp_module.parsed.document.nodes.get(parent_id)
            && parent_node.kind == NodeKind::ComponentSet
        {
            self.packed_components
                .insert((comp_module_path.to_owned(), parent_id.clone()));
            parent_id.clone()
        } else {
            comp_root_id.clone()
        };

        self.packed_modules.insert(comp_module_path.to_owned());
        self.pack_node_subtree(comp_module_path, &pack_root)?;

        // Clear parent when the target component's parent in its source file was not packed.
        let parent_is_dangling = self
            .nodes
            .get(&pack_root)
            .and_then(|n| n.parent.as_ref())
            .is_some_and(|p| !self.nodes.contains_key(p));
        if parent_is_dangling && let Some(root) = self.nodes.get_mut(&pack_root) {
            root.parent = None;
        }
        Ok(())
    }

    fn pack_node_subtree(&mut self, module_path: &str, node_id: &NodeId) -> DesignResult<()> {
        if let Some(existing_owner) = self.node_owners.get(node_id) {
            if existing_owner == module_path {
                return Ok(());
            }
            return Err(DesignError::Link(format!(
                "duplicate node id `{node_id}` defined in both `{existing_owner}` and `{module_path}`"
            )));
        }

        let Some(module) = self.graph.modules.get(module_path) else {
            return Err(DesignError::Link(format!(
                "module `{module_path}` missing from project graph"
            )));
        };
        let Some(orig_node) = module.parsed.document.nodes.get(node_id) else {
            return Err(DesignError::Link(format!(
                "node `{node_id}` referenced in `{module_path}` does not exist"
            )));
        };

        let mut node = orig_node.clone();
        let swapped_components =
            rewrite_node_refs(&mut node, module_path, self.graph, self.alias_tables)?;
        for comp_key in swapped_components {
            if !self.packed_components.contains(&comp_key) {
                self.pending_components.push_back(comp_key);
            }
        }

        if node.kind == NodeKind::Instance {
            let component = node.component_id.clone();
            let is_absent = |id: &NodeId| is_absent_component(id.as_str(), module_path, self.graph);
            if component.as_ref().is_some_and(is_absent) {
                if module.parsed.slot_fills.contains_key(&node.id) {
                    return Err(DesignError::Link(format!(
                        "instance `{}` in `{module_path}` fills slots of a component that is not in the file",
                        node.id
                    )));
                }
            } else if let Some(raw_comp_id) = component {
                let (comp_module_path, comp_root_id) = resolve_component_target(
                    raw_comp_id.as_str(),
                    module_path,
                    self.graph,
                    self.alias_tables,
                )?;
                node.component_id = Some(comp_root_id.clone());
                let comp_key = (comp_module_path.clone(), comp_root_id.clone());
                if !self.packed_components.contains(&comp_key) {
                    self.pending_components.push_back(comp_key);
                }
                self.pending_slot_instances.push((
                    module_path.to_owned(),
                    node.id.clone(),
                    comp_module_path,
                    comp_root_id,
                ));
            } else if module.parsed.slot_fills.contains_key(&node.id) {
                return Err(DesignError::Link(format!(
                    "instance `{}` in `{module_path}` provides slot fills without a component_id",
                    node.id
                )));
            }
        }

        if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            self.component_files
                .insert(node.id.as_str().to_owned(), module_path.to_owned());
        }

        let children_to_pack = node.children.clone();
        let slot_defaults_to_pack: Vec<(String, NodeId)> = module
            .parsed
            .slots
            .get(node_id)
            .map(|decls| {
                decls
                    .iter()
                    .flat_map(|d| {
                        d.default_children
                            .iter()
                            .map(move |cid| (d.name.clone(), cid.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let span = match module.parsed.spans.get(node_id) {
            Some(existing) => {
                let mut cloned = existing.clone();
                if cloned.file.is_empty() {
                    cloned.file = module_path.to_owned();
                }
                cloned
            }
            None => SourceSpan::file_only(module_path),
        };

        self.node_owners
            .insert(node_id.clone(), module_path.to_owned());
        self.node_to_file.insert(node_id.clone(), span);
        self.nodes.insert(node_id.clone(), node);

        for child_id in children_to_pack {
            self.pack_node_subtree(module_path, &child_id)?;
        }
        for (slot_name, default_child_id) in slot_defaults_to_pack {
            self.pack_node_subtree(module_path, &default_child_id)?;
            if let Some(default_node) = self.nodes.get_mut(&default_child_id) {
                default_node.parent = Some(node_id.clone());
                if default_node.slot_name.is_none() {
                    default_node.slot_name = Some(slot_name);
                }
            }
            if let Some(parent_node) = self.nodes.get_mut(node_id)
                && !parent_node.children.contains(&default_child_id)
            {
                parent_node.children.push(default_child_id);
            }
        }

        if let Some(decls) = module.parsed.slots.get(node_id)
            && decls.iter().any(|d| d.default_children.is_empty())
        {
            append_empty_slot_anchors(&mut self.nodes, node_id, decls);
        }

        Ok(())
    }

    pub(super) fn apply_instance_slots(
        &mut self,
        inst_module_path: &str,
        inst_id: &NodeId,
        comp_module_path: &str,
        comp_root_id: &NodeId,
    ) -> DesignResult<()> {
        let Some(inst_module) = self.graph.modules.get(inst_module_path) else {
            return Ok(());
        };
        let Some(comp_module) = self.graph.modules.get(comp_module_path) else {
            return Ok(());
        };

        let declared_slots = collect_component_slots(comp_module, comp_root_id);
        let declared_names: BTreeSet<&str> =
            declared_slots.iter().map(|(n, _)| n.as_str()).collect();
        let fills_opt = inst_module.parsed.slot_fills.get(inst_id);

        let mut fill_map: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
        if let Some(fills) = fills_opt {
            for fill in fills {
                if !declared_names.contains(fill.slot_name.as_str()) {
                    return Err(DesignError::Link(format!(
                        "instance `{inst_id}` in `{inst_module_path}` fills unknown slot `{}` not declared on component `{comp_root_id}`",
                        fill.slot_name
                    )));
                }
                if fill_map
                    .insert(fill.slot_name.clone(), fill.children.clone())
                    .is_some()
                {
                    return Err(DesignError::Link(format!(
                        "instance `{inst_id}` in `{inst_module_path}` fills slot `{}` more than once",
                        fill.slot_name
                    )));
                }
            }
        }

        if let Some(inst_node) = self.nodes.get(inst_id) {
            for child_id in &inst_node.children {
                if let Some(child_node) = self.nodes.get(child_id)
                    && let Some(slot_name) = &child_node.slot_name
                    && !declared_names.contains(slot_name.as_str())
                {
                    return Err(DesignError::Link(format!(
                        "instance `{inst_id}` in `{inst_module_path}` child `{child_id}` targets unknown slot `{slot_name}` not declared on component `{comp_root_id}`"
                    )));
                }
            }
        }

        if fill_map.is_empty() {
            return Ok(());
        }

        let mut new_children: Vec<NodeId> = Vec::new();
        let mut seen_children: BTreeSet<NodeId> = BTreeSet::new();
        let mut empty_slot_markers: Vec<String> = Vec::new();

        for (slot_name, _) in &declared_slots {
            if let Some(filled_children) = fill_map.get(slot_name) {
                if filled_children.is_empty() {
                    empty_slot_markers.push(format!("{EMPTY_SLOT_OVERRIDE_PREFIX}{slot_name}"));
                    continue;
                }
                for child_id in filled_children {
                    self.pack_node_subtree(inst_module_path, child_id)?;
                    if let Some(child_node) = self.nodes.get_mut(child_id) {
                        child_node.parent = Some(inst_id.clone());
                        child_node.slot_name = Some(slot_name.clone());
                    }
                    if seen_children.insert(child_id.clone()) {
                        new_children.push(child_id.clone());
                    }
                }
            }
        }

        if let Some(inst_node) = self.nodes.get_mut(inst_id) {
            let existing = std::mem::take(&mut inst_node.children);
            for child_id in existing {
                if seen_children.insert(child_id.clone()) {
                    new_children.push(child_id);
                }
            }
            inst_node.children = new_children;
            let empty_marker_value = OverrideValue::Property(PropertyValue::Array(Vec::new()));
            for target_path in empty_slot_markers {
                if !inst_node
                    .instance_overrides
                    .iter()
                    .any(|ov| ov.target_path == target_path && ov.value == empty_marker_value)
                {
                    inst_node.instance_overrides.push(InstanceOverride {
                        target_path,
                        value: empty_marker_value.clone(),
                    });
                }
            }
        }

        Ok(())
    }
}

fn append_empty_slot_anchors(
    nodes: &mut BTreeMap<NodeId, NodeRecord>,
    node_id: &NodeId,
    decls: &[SlotDecl],
) {
    let Some(node) = nodes.get(node_id) else {
        return;
    };
    let anchors = empty_slot_anchors(nodes, node, decls);
    if let Some(node) = nodes.get_mut(node_id) {
        node.instance_overrides.extend(
            anchors
                .iter()
                .map(|(slot_name, order_key)| slot_anchor_override(slot_name, order_key)),
        );
    }
}

/// The empty slots of `node` that it has no anchor for, each with the order key of its place.
pub(crate) fn empty_slot_anchors(
    nodes: &BTreeMap<NodeId, NodeRecord>,
    node: &NodeRecord,
    decls: &[SlotDecl],
) -> Vec<(String, String)> {
    let siblings = &node.children;
    let valid_order_key = |id: &NodeId| -> Option<String> {
        nodes
            .get(id)
            .map(|n| n.order_key.as_str())
            .filter(|k| is_valid_order_key(k))
            .map(ToOwned::to_owned)
    };
    let mut anchors: Vec<(String, String)> = Vec::new();
    let mut last_anchor_key: Option<String> = None;
    for (decl_idx, decl) in decls.iter().enumerate() {
        if !decl.default_children.is_empty() {
            last_anchor_key = None;
            continue;
        }
        if decl.name.is_empty() {
            continue;
        }

        let target_path = format!("{SLOT_ANCHOR_OVERRIDE_PREFIX}{}", decl.name);
        if let Some(existing_ov) = node
            .instance_overrides
            .iter()
            .find(|ov| ov.target_path == target_path)
        {
            if let OverrideValue::Property(PropertyValue::String(existing_key)) = &existing_ov.value
                && is_valid_order_key(existing_key)
            {
                last_anchor_key = Some(existing_key.clone());
            }
            continue;
        }
        if let Some((_, own)) = anchors.iter().find(|(name, _)| *name == decl.name) {
            last_anchor_key = Some(own.clone());
            continue;
        }

        let prev_default_child = decls[..decl_idx]
            .iter()
            .rev()
            .find_map(|d| d.default_children.last());
        let next_default_child = decls[decl_idx + 1..]
            .iter()
            .find_map(|d| d.default_children.first());

        let lower_key: Option<String> = if let Some(prev_anchor) = &last_anchor_key {
            Some(prev_anchor.clone())
        } else if let Some(prev_key) = prev_default_child.and_then(valid_order_key) {
            Some(prev_key)
        } else if let Some(next_id) = next_default_child {
            siblings
                .iter()
                .position(|cid| cid == next_id)
                .filter(|&pos| pos > 0)
                .and_then(|pos| valid_order_key(&siblings[pos - 1]))
        } else if prev_default_child.is_none() {
            siblings.iter().rev().find_map(valid_order_key)
        } else {
            None
        };

        let mut upper_key: Option<String> =
            if let Some(next_key) = next_default_child.and_then(valid_order_key) {
                Some(next_key)
            } else if let Some(prev_id) = prev_default_child {
                siblings
                    .iter()
                    .position(|cid| cid == prev_id)
                    .and_then(|pos| siblings.get(pos + 1))
                    .and_then(valid_order_key)
            } else {
                None
            };

        if let (Some(l), Some(u)) = (lower_key.as_deref(), upper_key.as_deref())
            && l >= u
        {
            upper_key = None;
        }

        let anchor_key = order_key_between(lower_key.as_deref(), upper_key.as_deref())
            .unwrap_or_else(|_| order_key_first());
        last_anchor_key = Some(anchor_key.clone());
        anchors.push((decl.name.clone(), anchor_key));
    }
    anchors
}

fn collect_component_slots(
    comp_module: &LoadedModule,
    comp_root_id: &NodeId,
) -> Vec<(String, Vec<NodeId>)> {
    let mut subtree_ids: Vec<NodeId> = Vec::new();
    let mut visited: BTreeSet<NodeId> = BTreeSet::new();
    let mut queue: VecDeque<NodeId> = VecDeque::from([comp_root_id.clone()]);
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id.clone()) {
            continue;
        }
        subtree_ids.push(id.clone());
        if let Some(node) = comp_module.parsed.document.nodes.get(&id) {
            for child in &node.children {
                queue.push_back(child.clone());
            }
        }
    }

    let mut ordered_names: Vec<String> = Vec::new();
    let mut defaults_by_name: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();

    for id in &subtree_ids {
        if let Some(decls) = comp_module.parsed.slots.get(id) {
            for decl in decls {
                if let Entry::Vacant(entry) = defaults_by_name.entry(decl.name.clone()) {
                    ordered_names.push(decl.name.clone());
                    entry.insert(decl.default_children.clone());
                }
            }
        }
    }

    for id in &subtree_ids {
        let Some(node) = comp_module.parsed.document.nodes.get(id) else {
            continue;
        };
        let Some(slot_name) = &node.slot_name else {
            continue;
        };
        let fallback_defaults = if node.children.is_empty() {
            vec![node.id.clone()]
        } else {
            node.children.clone()
        };
        match defaults_by_name.get_mut(slot_name) {
            Some(existing) if existing.is_empty() => {
                *existing = fallback_defaults;
            }
            Some(_) => {}
            None => {
                ordered_names.push(slot_name.clone());
                defaults_by_name.insert(slot_name.clone(), fallback_defaults);
            }
        }
    }

    ordered_names
        .into_iter()
        .map(|name| {
            let defaults = defaults_by_name.remove(&name).unwrap_or_default();
            (name, defaults)
        })
        .collect()
}
