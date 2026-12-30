//! In which order the linker and the scene draw the children of a node that has slots.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{AkDesignDocument, NodeId, NodeKind, NodeRecord, SlotDecl, SlotFill};
use crate::linker::empty_slot_anchors;

/// A `slot` block and the children in it.
pub(super) type SlotBlock<'a> = (&'a str, Vec<&'a NodeId>);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct PaintOrder<'a> {
    /// In an instance those without a slot, else all.
    children: Vec<&'a NodeId>,
    /// In an instance the children that fill each slot.
    fills: BTreeMap<&'a str, Vec<&'a NodeId>>,
    /// Each empty slot with the number of children drawn below it, from below to above.
    empty_slots: Vec<(String, usize)>,
}

impl<'a> PaintOrder<'a> {
    pub(super) fn of_module(
        doc: &'a AkDesignDocument,
        slots: &'a BTreeMap<NodeId, Vec<SlotDecl>>,
        slot_fills: &'a BTreeMap<NodeId, Vec<SlotFill>>,
        node: &'a NodeRecord,
    ) -> Self {
        let is_known = |id: &&NodeId| doc.nodes.contains_key(*id);
        let children: Vec<_> = node.children.iter().filter(is_known).collect();
        let blocks: Vec<SlotBlock<'a>> = if node.kind == NodeKind::Instance {
            let fills = slot_fills.get(&node.id).into_iter().flatten();
            fills
                .map(|fill| (fill.slot_name.as_str(), fill.children.iter().collect()))
                .collect()
        } else {
            let decls = slots.get(&node.id).into_iter().flatten();
            decls
                .map(|decl| (decl.name.as_str(), decl.default_children.iter().collect()))
                .collect()
        };
        Self::new(doc, node, &children, &blocks)
    }

    pub(super) fn new(
        doc: &'a AkDesignDocument,
        node: &NodeRecord,
        children: &[&'a NodeId],
        blocks: &[SlotBlock<'a>],
    ) -> Self {
        if node.kind != NodeKind::Instance {
            return Self {
                children: children.to_vec(),
                fills: BTreeMap::new(),
                empty_slots: empty_slots(doc, node, blocks),
            };
        }
        // The linker puts what stands in a block in front of the loose children of the same slot.
        let mut fills: BTreeMap<&str, Vec<&NodeId>> = BTreeMap::new();
        for (name, own) in blocks {
            fills.entry(name).or_default().extend(own);
        }
        let in_blocks: BTreeSet<&NodeId> = fills.values().flatten().copied().collect();
        let mut without_slot = Vec::new();
        for &child in children {
            if in_blocks.contains(child) {
                continue;
            }
            match doc
                .nodes
                .get(child)
                .and_then(|own| own.slot_name.as_deref())
            {
                Some(slot) => fills.entry(slot).or_default().push(child),
                None => without_slot.push(child),
            }
        }
        Self {
            children: without_slot,
            fills,
            empty_slots: Vec::new(),
        }
    }
}

fn empty_slots(
    doc: &AkDesignDocument,
    node: &NodeRecord,
    blocks: &[SlotBlock<'_>],
) -> Vec<(String, usize)> {
    if blocks.iter().all(|(_, own)| !own.is_empty()) {
        return Vec::new();
    }
    let decls: Vec<SlotDecl> = blocks
        .iter()
        .map(|(name, own)| SlotDecl {
            name: (*name).to_owned(),
            default_children: own.iter().map(|&id| id.clone()).collect(),
        })
        .collect();
    let mut anchors = empty_slot_anchors(&doc.nodes, node, &decls);
    anchors.sort_by(|(_, a), (_, b)| a.cmp(b));
    let order_key = |id: &NodeId| doc.nodes.get(id).map_or("", |own| own.order_key.as_str());
    let below = |anchor: &str| {
        let above = node.children.iter().position(|id| {
            let own = order_key(id);
            !own.is_empty() && anchor <= own
        });
        above.unwrap_or(node.children.len())
    };
    anchors
        .into_iter()
        .map(|(name, anchor)| (name, below(&anchor)))
        .collect()
}
