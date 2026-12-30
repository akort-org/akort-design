//! Puts components that have a file of their own back into the layers that they lie in, as `child_order` in the manifest says.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{NodeId, NodeKind, NodeRecord, PageMeta, placed_like, stands_for};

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

/// Lists name what lay there when the project was written: a layer or component that has gone since is no mistake.
pub(super) fn place_nested_components(
    child_order: &BTreeMap<String, Vec<String>>,
    nodes: &mut BTreeMap<NodeId, NodeRecord>,
    pages: &mut [PageMeta],
) {
    let mut placed = BTreeSet::new();
    for (parent_id, order) in child_order {
        place_in(&NodeId::new(parent_id.as_str()), order, nodes, &mut placed);
    }
    for page in pages {
        page.root_children.retain(|root| !placed.contains(root));
    }
}

/// Places the components of one layer, each once, so that the time grows with the length of `order` alone.
fn place_in(
    parent_id: &NodeId,
    order: &[String],
    nodes: &mut BTreeMap<NodeId, NodeRecord>,
    placed: &mut BTreeSet<NodeId>,
) {
    let around = layers_around(nodes, parent_id);
    let Some(parent) = around.first() else {
        return;
    };
    // Only screens have stand-ins, so one that is missing was deleted, and the component with it.
    let is_on_screen = around.last().is_some_and(|root| root.is_artboard);
    let around: BTreeSet<NodeId> = around.iter().map(|node| node.id.clone()).collect();
    let children = parent.children.clone();
    let mut present: BTreeSet<NodeId> = children.iter().cloned().collect();
    // An instance that was in the layer from the start is in the list itself.
    let listed: BTreeSet<&str> = order.iter().map(String::as_str).collect();
    let mut stand_ins: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for child in &children {
        let node = nodes
            .get(child)
            .filter(|_| !listed.contains(child.as_str()));
        if let Some(component) = node.and_then(stands_for) {
            let first = stand_ins.entry(component.clone());
            first.or_insert_with(|| child.clone());
        }
    }

    let mut in_place_of: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut behind: BTreeMap<Option<NodeId>, Vec<NodeId>> = BTreeMap::new();
    // The last child of the list so far that the layer has, or that a component was put behind.
    let mut anchor = None;
    for id in order {
        let id = NodeId::new(id.as_str());
        if present.contains(&id) {
            anchor = Some(id);
            continue;
        }
        let component = nodes.get(&id).filter(|node| {
            let is_component = matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet);
            is_component && node.parent.is_none() && !around.contains(&id)
        });
        let Some(component) = component else {
            continue;
        };
        let stand_in = stand_ins.get(&id);
        let place = match stand_in {
            Some(own) => nodes.get(own).and_then(|own| placed_like(component, own)),
            None => (!is_on_screen).then(|| component.clone()),
        };
        let Some(mut component) = place else {
            continue;
        };
        component.parent = Some(parent_id.clone());
        if let Some(own) = stand_in {
            nodes.remove(own);
            in_place_of.insert(own.clone(), id.clone());
            present.insert(id.clone());
            anchor = Some(id.clone());
        } else {
            behind.entry(anchor.clone()).or_default().push(id.clone());
        }
        nodes.insert(id.clone(), component);
        placed.insert(id);
    }

    let mut all = behind.remove(&None).unwrap_or_default();
    for child in children {
        let child = in_place_of.remove(&child).unwrap_or(child);
        let after = behind.remove(&Some(child.clone()));
        all.push(child);
        all.extend(after.into_iter().flatten());
    }
    if let Some(parent) = nodes.get_mut(parent_id) {
        parent.children = all;
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A manifest from elsewhere may name as many as a project can have; this took minutes.
    #[test]
    fn ten_thousand_components_of_one_layer_are_placed_at_once() {
        const COUNT: usize = 10_000;
        let node = |id: &str, kind| NodeRecord {
            id: NodeId::new(id),
            kind,
            ..NodeRecord::default()
        };
        let ids: Vec<String> = (0..COUNT).map(|i| format!("c{i}")).collect();
        let mut nodes = BTreeMap::new();
        let mut holder = node("holder", NodeKind::Section);
        // Every other child is there already.
        for (i, id) in ids.iter().enumerate() {
            let mut own = node(id, NodeKind::Component);
            if i % 2 == 1 {
                own = node(id, NodeKind::Rectangle);
                own.parent = Some(holder.id.clone());
                holder.children.push(own.id.clone());
            }
            nodes.insert(own.id.clone(), own);
        }
        nodes.insert(holder.id.clone(), holder);
        let mut pages = [PageMeta {
            background_token: None,
            root_children: nodes.keys().cloned().collect(),
            ..PageMeta::default()
        }];
        let start = Instant::now();
        let order = BTreeMap::from([("holder".to_owned(), ids.clone())]);
        place_nested_components(&order, &mut nodes, &mut pages);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let children = nodes[&NodeId::new("holder")].children.iter();
        assert!(children.map(NodeId::as_str).eq(&ids));
        assert_eq!(pages[0].root_children.len(), COUNT / 2 + 1);
    }
}
