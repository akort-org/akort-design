//! Which components get a file of their own, asked for every node of a document.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, NodeId, NodeKind, NodeRecord, OverrideValue};

use super::partition::{is_top_level_on_page, max_ast_depth_error};

/// Looks the instances of a component up instead of searching the document for each question.
pub(crate) struct ComponentPlaces<'d> {
    doc: &'d AkDesignDocument,
    max_ast_depth: usize,
    /// Instances by the reference to their component or to one that they swap in, whole and without the module.
    by_key: HashMap<&'d str, Vec<&'d NodeId>>,
    unique_source_ids: HashSet<&'d str>,
    known: RefCell<BTreeMap<&'d NodeId, bool>>,
}

/// The names under which `instance` asks for components.
fn component_keys(instance: &NodeRecord) -> impl Iterator<Item = &str> {
    let swaps = instance
        .instance_overrides
        .iter()
        .filter_map(|ov| match &ov.value {
            OverrideValue::ComponentSwap(component) => Some(component),
            _ => None,
        });
    let references = instance.component_id.iter().chain(swaps);
    references.flat_map(|reference| {
        let raw = reference.as_str();
        let symbol = raw.split_once("::").or_else(|| raw.split_once('.'));
        std::iter::once(raw).chain(symbol.map(|(_, symbol)| symbol))
    })
}

impl<'d> ComponentPlaces<'d> {
    pub(crate) fn new(doc: &'d AkDesignDocument, max_ast_depth: usize) -> Self {
        let mut by_key: HashMap<&str, Vec<&NodeId>> = HashMap::new();
        let mut source_id_counts: HashMap<&str, usize> = HashMap::new();
        for (id, node) in &doc.nodes {
            if let Some(sid) = &node.source_id {
                *source_id_counts.entry(sid.as_str()).or_insert(0) += 1;
            }
            if node.kind != NodeKind::Instance {
                continue;
            }
            for key in component_keys(node) {
                let instances = by_key.entry(key).or_default();
                if instances.last() != Some(&id) {
                    instances.push(id);
                }
            }
        }
        let unique_source_ids = source_id_counts
            .into_iter()
            .filter_map(|(sid, count)| (count == 1).then_some(sid))
            .collect();
        Self {
            doc,
            max_ast_depth,
            by_key,
            unique_source_ids,
            known: RefCell::default(),
        }
    }

    /// Whether an instance of the component or of a variant in it lies outside its own screen.
    fn is_instanced_outside(&self, comp_root_id: &NodeId) -> DesignResult<bool> {
        let (doc, max_ast_depth) = (self.doc, self.max_ast_depth);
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
                if depth > max_ast_depth {
                    return Err(max_ast_depth_error(depth, max_ast_depth));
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
                if let Some(sid) = &node.source_id
                    && self.unique_source_ids.contains(sid.as_str())
                {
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
                if depth > max_ast_depth {
                    return Err(max_ast_depth_error(depth, max_ast_depth));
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

        let instances = target_keys.iter().filter_map(|key| self.by_key.get(key));
        let instances: BTreeSet<&NodeId> = instances.flatten().copied().collect();
        for inst_id in instances {
            let Some(inst) = doc.nodes.get(inst_id) else {
                continue;
            };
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
                if depth > max_ast_depth {
                    return Err(max_ast_depth_error(depth, max_ast_depth));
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

    /// Whether the component `node_id` gets a file of its own.
    pub(crate) fn should_extract(&self, node_id: &NodeId) -> DesignResult<bool> {
        let Some((node_id, node)) = self.doc.nodes.get_key_value(node_id) else {
            return Ok(false);
        };
        if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            return Ok(false);
        }
        if is_top_level_on_page(self.doc, node_id) {
            return Ok(true);
        }
        if let Some(&known) = self.known.borrow().get(node_id) {
            return Ok(known);
        }
        let is_outside = self.is_instanced_outside(node_id)?;
        self.known.borrow_mut().insert(node_id, is_outside);
        Ok(is_outside)
    }

    fn has_ancestor(&self, node_id: &NodeId, or_screen: bool) -> DesignResult<bool> {
        let doc = self.doc;
        let mut visited = BTreeSet::new();
        let mut current = doc.nodes.get(node_id).and_then(|n| n.parent.as_ref());
        let mut depth = 0usize;
        while let Some(parent_id) = current {
            if !visited.insert(parent_id) {
                break;
            }
            let Some(parent_node) = doc.nodes.get(parent_id) else {
                break;
            };
            depth = depth.saturating_add(1);
            if depth > self.max_ast_depth {
                return Err(max_ast_depth_error(depth, self.max_ast_depth));
            }
            if (or_screen && parent_node.is_artboard && is_top_level_on_page(doc, parent_id))
                || self.should_extract(parent_id)?
            {
                return Ok(true);
            }
            current = parent_node.parent.as_ref();
        }
        Ok(false)
    }

    pub(crate) fn has_extracted_component_above(&self, node_id: &NodeId) -> DesignResult<bool> {
        self.has_ancestor(node_id, false)
    }

    /// Like [`Self::has_extracted_component_above`], but a top-level screen counts too.
    pub(crate) fn has_extracted_above(&self, node_id: &NodeId) -> DesignResult<bool> {
        self.has_ancestor(node_id, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::DesignResult;
    use crate::ir::{InstanceOverride, PageMeta};

    /// The rule as a search through the whole document.
    fn searched(
        doc: &AkDesignDocument,
        comp_root_id: &NodeId,
        max_ast_depth: usize,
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
                if depth > max_ast_depth {
                    return Err(max_ast_depth_error(depth, max_ast_depth));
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

        let mut source_id_counts: HashMap<&str, usize> = HashMap::new();
        for node in doc.nodes.values() {
            if let Some(sid) = &node.source_id {
                *source_id_counts.entry(sid.as_str()).or_insert(0) += 1;
            }
        }
        let mut target_keys: BTreeSet<&str> = BTreeSet::new();
        for &tid in &target_ids {
            target_keys.insert(tid.as_str());
            if let Some(node) = doc.nodes.get(tid) {
                if let Some(sid) = &node.source_id
                    && source_id_counts.get(sid.as_str()).copied() == Some(1)
                {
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
                if depth > max_ast_depth {
                    return Err(max_ast_depth_error(depth, max_ast_depth));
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
            let matches_ref = |comp_ref: &NodeId| {
                let raw = comp_ref.as_str();
                target_keys.contains(raw)
                    || raw
                        .split_once("::")
                        .or_else(|| raw.split_once('.'))
                        .is_some_and(|(_, sym)| target_keys.contains(sym))
            };
            let matches_target = inst.component_id.as_ref().is_some_and(matches_ref)
            || inst.instance_overrides.iter().any(|ov| {
                matches!(&ov.value, OverrideValue::ComponentSwap(comp_ref) if matches_ref(comp_ref))
            });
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
                if depth > max_ast_depth {
                    return Err(max_ast_depth_error(depth, max_ast_depth));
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

    /// A forest from a small generator: screens, sections, components with variants, and instances by every kind of name.
    fn document(mut seed: u64) -> AkDesignDocument {
        let mut below = |limit: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % limit
        };
        let id = |index: usize| NodeId::new(format!("n{index:02}"));
        let mut doc = AkDesignDocument::default();
        for index in 0..60 {
            let parent = (index > 0 && below(5) > 0).then(|| below(index));
            let kind = [
                NodeKind::Frame,
                NodeKind::Component,
                NodeKind::ComponentSet,
                NodeKind::Instance,
                NodeKind::Instance,
                NodeKind::Section,
            ][below(6)];
            let target = below(60);
            let named = [
                id(target),
                NodeId::new(format!("ui.n{target:02}")),
                NodeId::new(format!("ui::Name {target}")),
                NodeId::new(format!("Name {target}")),
            ];
            let mut node = NodeRecord {
                id: id(index),
                name: format!("Name {}", index % 40),
                parent: parent.map(id),
                is_artboard: kind == NodeKind::Frame && below(2) == 0,
                kind,
                ..NodeRecord::default()
            };
            if kind == NodeKind::Instance {
                node.component_id = Some(named[below(4)].clone());
                if below(3) == 0 {
                    node.instance_overrides.push(InstanceOverride {
                        target_path: String::new(),
                        value: OverrideValue::ComponentSwap(named[below(4)].clone()),
                    });
                }
            }
            if let Some(parent) = parent {
                let parent = doc.nodes.get_mut(&id(parent)).unwrap();
                parent.children.push(id(index));
            }
            doc.nodes.insert(id(index), node);
        }
        doc.pages.push(PageMeta {
            id: NodeId::new("page"),
            name: "Page".to_owned(),
            background: None,
            background_token: None,
            root_children: Vec::new(),
        });
        doc
    }

    #[test]
    fn looking_up_finds_what_a_search_finds() {
        let mut counts = [0; 3];
        for seed in 0..200 {
            let doc = document(seed);
            for max_ast_depth in [3, 256] {
                let places = ComponentPlaces::new(&doc, max_ast_depth);
                for (id, node) in &doc.nodes {
                    let is_component =
                        matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet);
                    if !is_component || is_top_level_on_page(&doc, id) {
                        continue;
                    }
                    let text = |result: DesignResult<bool>| result.map_err(|err| err.to_string());
                    let expected = text(searched(&doc, id, max_ast_depth));
                    counts[expected.as_ref().map_or(2, |found| usize::from(*found))] += 1;
                    for _ in 0..2 {
                        assert_eq!(text(places.should_extract(id)), expected, "{seed} {id}");
                    }
                }
            }
        }
        assert!(counts.iter().all(|count| *count > 100), "{counts:?}");
    }
}
