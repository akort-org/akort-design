//! Puts components that have a file of their own back into the layers that they lie in, as `child_order` in the manifest says.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{NodeId, NodeKind, NodeRecord, PageMeta, may_stand_for, placed_like};

/// `node_id` and the layers around it, from inside to outside.
fn layers_around<'a>(
    nodes: &'a BTreeMap<NodeId, NodeRecord>,
    node_id: &NodeId,
) -> Vec<&'a NodeRecord> {
    let mut seen = BTreeSet::new();
    let mut layers = Vec::new();
    let mut current = nodes.get(node_id);
    while let Some(node) = current.filter(|node| seen.insert(&node.id)) {
        layers.push(node);
        current = node.parent.as_ref().and_then(|id| nodes.get(id));
    }
    layers
}

/// Where the child after `before` goes: behind the last of these that `children` has.
fn position_after(children: &[NodeId], before: &[String]) -> usize {
    let last = before.iter().rev();
    let mut found = last.filter_map(|id| children.iter().position(|c| c.as_str() == id));
    found.next().map_or(0, |at| at + 1)
}

/// Lists name what lay there when the project was written: a layer or component that has gone since is no mistake.
pub(super) fn place_nested_components(
    child_order: &BTreeMap<String, Vec<String>>,
    nodes: &mut BTreeMap<NodeId, NodeRecord>,
    pages: &mut [PageMeta],
) {
    for (parent_id, order) in child_order {
        let parent_id = NodeId::new(parent_id.as_str());
        for (at, id) in order.iter().enumerate() {
            let id = NodeId::new(id.as_str());
            let (Some(parent), Some(component)) = (nodes.get(&parent_id), nodes.get(&id)) else {
                continue;
            };
            let is_component =
                matches!(component.kind, NodeKind::Component | NodeKind::ComponentSet);
            let around = layers_around(nodes, &parent_id);
            let is_free = component.parent.is_none() && around.iter().all(|node| node.id != id);
            if !is_component || !is_free {
                continue;
            }
            // An instance that was in the layer from the start is in the list itself.
            let stand_in = parent.children.iter().find(|child| {
                let is_new = !order.iter().any(|own| own == child.as_str());
                let node = nodes.get(*child).filter(|_| is_new);
                node.is_some_and(|node| may_stand_for(node, &id))
            });
            let stand_in = stand_in.cloned();
            // Only screens have stand-ins, so one that is missing was deleted, and the component with it.
            let is_on_screen = around.last().is_some_and(|root| root.is_artboard);
            let was_deleted = stand_in.is_none() && is_on_screen;
            let place = match &stand_in {
                Some(own) => nodes.get(own).and_then(|own| placed_like(component, own)),
                None => (!was_deleted).then(|| component.clone()),
            };
            let Some(mut placed) = place else {
                continue;
            };
            placed.parent = Some(parent_id.clone());
            let mut children = parent.children.clone();
            let index = match &stand_in {
                Some(own) => children.iter().position(|child| child == own),
                None => None,
            };
            match index {
                Some(index) => children[index] = id.clone(),
                None => children.insert(position_after(&children, &order[..at]), id.clone()),
            }
            if let Some(parent) = nodes.get_mut(&parent_id) {
                parent.children = children;
            }
            if let Some(own) = &stand_in {
                nodes.remove(own);
            }
            for page in &mut *pages {
                page.root_children.retain(|root| *root != id);
            }
            nodes.insert(id, placed);
        }
    }
}
