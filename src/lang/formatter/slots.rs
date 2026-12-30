//! The children of a node with the `slot` blocks they stand in.

use std::collections::BTreeMap;

use crate::ir::{NodeId, NodeKind, NodeRecord, SlotFill};

use super::module::FormatCtx;
use super::nodes::FormatOp;
use super::paint_order::{PaintOrder, SlotBlock};

/// Joins the children of a slot in one block, unless that would change what is drawn above what.
pub(super) fn push_children<'a>(
    ops: &mut Vec<FormatOp<'a>>,
    ctx: &FormatCtx<'a>,
    node: &'a NodeRecord,
    child_indent: usize,
) {
    let start = ops.len();
    let as_written = ctx.as_written.contains(&node.id);
    push_children_as(ops, ctx, node, child_indent, as_written);
    if !as_written && !keeps_paint_order(ctx, node, &ops[start..]) {
        ops.truncate(start);
        push_children_as(ops, ctx, node, child_indent, true);
    }
}

fn keeps_paint_order(ctx: &FormatCtx<'_>, node: &NodeRecord, ops: &[FormatOp<'_>]) -> bool {
    let mut blocks: Vec<SlotBlock<'_>> = Vec::new();
    let mut children: Vec<&NodeId> = Vec::new();
    let mut is_open = false;
    for op in ops {
        match op {
            FormatOp::OpenSlot { name, .. } => {
                blocks.push((name, Vec::new()));
                is_open = true;
            }
            FormatOp::EmptySlot { name, .. } => blocks.push((name, Vec::new())),
            FormatOp::CloseBlock { .. } => is_open = false,
            FormatOp::Node { node, .. } => {
                children.push(&node.id);
                if let Some((_, own)) = blocks.last_mut().filter(|_| is_open) {
                    own.push(&node.id);
                }
            }
        }
    }
    if blocks.is_empty() {
        return true;
    }
    let written = PaintOrder::of_module(ctx.doc, ctx.slots, ctx.slot_fills, node);
    written == PaintOrder::new(ctx.doc, node, &children, &blocks)
}

fn push_children_as<'a>(
    ops: &mut Vec<FormatOp<'a>>,
    ctx: &FormatCtx<'a>,
    node: &'a NodeRecord,
    child_indent: usize,
    as_written: bool,
) {
    let node_slots = ctx.slots.get(&node.id).map(Vec::as_slice).unwrap_or(&[]);
    let node_slot_fills = ctx
        .slot_fills
        .get(&node.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut emitted = vec![false; node.children.len()];
    let mut explicit_claimed = vec![false; node.children.len()];
    let mut fill_match_starts: BTreeMap<usize, usize> = BTreeMap::new();
    let claim_slots = |claimed: &mut [bool]| {
        let mut search_from = 0usize;
        for s in node_slots {
            if !s.default_children.is_empty()
                && let Some(rel) = node.children[search_from..]
                    .windows(s.default_children.len())
                    .enumerate()
                    .find_map(|(offset, w)| {
                        let start = search_from + offset;
                        (w == s.default_children.as_slice()
                            && claimed[start..start + s.default_children.len()]
                                .iter()
                                .all(|c| !*c))
                        .then_some(offset)
                    })
            {
                let pos = search_from + rel;
                for flag in &mut claimed[pos..pos + s.default_children.len()] {
                    *flag = true;
                }
                search_from = pos + s.default_children.len();
            }
        }
    };
    let claim_fills = |claimed: &mut [bool], starts: &mut BTreeMap<usize, usize>| {
        let mut search_from = 0usize;
        for (k, sf) in node_slot_fills.iter().enumerate() {
            if !sf.children.is_empty()
                && let Some(rel) = node.children[search_from..]
                    .windows(sf.children.len())
                    .enumerate()
                    .find_map(|(offset, w)| {
                        let start = search_from + offset;
                        (w == sf.children.as_slice()
                            && claimed[start..start + sf.children.len()]
                                .iter()
                                .all(|c| !*c))
                        .then_some(offset)
                    })
            {
                let pos = search_from + rel;
                for flag in &mut claimed[pos..pos + sf.children.len()] {
                    *flag = true;
                }
                starts.insert(k, pos);
                search_from = pos + sf.children.len();
            }
        }
    };
    if node.kind != NodeKind::Instance {
        claim_slots(&mut explicit_claimed);
        claim_fills(&mut explicit_claimed, &mut fill_match_starts);
    } else {
        claim_fills(&mut explicit_claimed, &mut fill_match_starts);
        claim_slots(&mut explicit_claimed);
    }

    let mut loose_by_slot: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, cid) in node.children.iter().enumerate() {
        if !explicit_claimed[idx]
            && !as_written
            && let Some(sname) = ctx.doc.nodes.get(cid).and_then(|c| c.slot_name.as_deref())
        {
            loose_by_slot.entry(sname).or_default().push(idx);
        }
    }

    let mut target_fill_for_loose: BTreeMap<&str, usize> = BTreeMap::new();
    if node.kind == NodeKind::Instance && !loose_by_slot.is_empty() {
        let mut last_matched: BTreeMap<&str, usize> = BTreeMap::new();
        let mut last_empty: BTreeMap<&str, usize> = BTreeMap::new();
        for (k, sf) in node_slot_fills.iter().enumerate() {
            let sname = sf.slot_name.as_str();
            if !loose_by_slot.contains_key(sname) {
                continue;
            }
            if fill_match_starts.contains_key(&k) {
                last_matched.insert(sname, k);
            } else if sf.children.is_empty() {
                last_empty.insert(sname, k);
            }
        }
        for &sname in loose_by_slot.keys() {
            if let Some(&k) = last_matched.get(sname).or_else(|| last_empty.get(sname)) {
                target_fill_for_loose.insert(sname, k);
            }
        }
    }

    let emit_empty_fill = |ops: &mut Vec<FormatOp<'a>>,
                           emitted: &mut [bool],
                           fill_idx: usize,
                           empty: &'a SlotFill| {
        if !empty.children.is_empty() {
            return;
        }
        let sname = empty.slot_name.as_str();
        if target_fill_for_loose.get(sname) == Some(&fill_idx)
            && let Some(loose_indices) = loose_by_slot.get(sname)
        {
            let pending: Vec<usize> = loose_indices
                .iter()
                .copied()
                .filter(|&idx| !emitted[idx])
                .collect();
            if !pending.is_empty() {
                ops.push(FormatOp::OpenSlot {
                    name: sname,
                    indent: child_indent,
                });
                for idx in pending {
                    emitted[idx] = true;
                    if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                        ops.push(FormatOp::Node {
                            node: slot_child,
                            indent: child_indent + 1,
                            enclosing_slot: Some(sname),
                        });
                    }
                }
                ops.push(FormatOp::CloseBlock {
                    indent: child_indent,
                });
                return;
            }
        }
        ops.push(FormatOp::EmptySlot {
            name: sname,
            indent: child_indent,
        });
    };

    let mut slot_cursor = 0usize;
    let mut fill_cursor = 0usize;
    let mut i = 0usize;
    while i < node.children.len() {
        if emitted[i] {
            i += 1;
            continue;
        }
        let remaining = &node.children[i..];
        let matched_slot = if node.kind != NodeKind::Instance {
            node_slots[slot_cursor..]
                .iter()
                .position(|s| {
                    !s.default_children.is_empty() && remaining.starts_with(&s.default_children)
                })
                .map(|rel_k| {
                    let abs_k = slot_cursor + rel_k;
                    (false, abs_k, node_slots[abs_k].name.as_str())
                })
        } else {
            None
        };
        let matched_fill = if matched_slot.is_none() {
            node_slot_fills[fill_cursor..]
                .iter()
                .position(|sf| !sf.children.is_empty() && remaining.starts_with(&sf.children))
                .map(|rel_k| {
                    let abs_k = fill_cursor + rel_k;
                    (true, abs_k, node_slot_fills[abs_k].slot_name.as_str())
                })
        } else {
            None
        };
        let matched = matched_slot.or(matched_fill).or_else(|| {
            if node.kind == NodeKind::Instance {
                node_slots[slot_cursor..]
                    .iter()
                    .position(|s| {
                        !s.default_children.is_empty() && remaining.starts_with(&s.default_children)
                    })
                    .map(|rel_k| {
                        let abs_k = slot_cursor + rel_k;
                        (false, abs_k, node_slots[abs_k].name.as_str())
                    })
            } else {
                None
            }
        });

        if let Some((is_fill, abs_k, slot_name)) = matched {
            let run_len = if is_fill {
                for (k, empty) in node_slot_fills[fill_cursor..abs_k].iter().enumerate() {
                    emit_empty_fill(ops, &mut emitted, fill_cursor + k, empty);
                }
                fill_cursor = abs_k + 1;
                node_slot_fills[abs_k].children.len()
            } else {
                for empty in &node_slots[slot_cursor..abs_k] {
                    if empty.default_children.is_empty() {
                        ops.push(FormatOp::EmptySlot {
                            name: empty.name.as_str(),
                            indent: child_indent,
                        });
                    }
                }
                slot_cursor = abs_k + 1;
                node_slots[abs_k].default_children.len()
            };
            let attached_loose = if is_fill && target_fill_for_loose.get(slot_name) == Some(&abs_k)
            {
                loose_by_slot.get(slot_name).map(Vec::as_slice)
            } else {
                None
            };
            let mut grouped_indices = Vec::new();
            if let Some(loose_indices) = attached_loose {
                for &idx in loose_indices {
                    if idx < i && !emitted[idx] {
                        grouped_indices.push(idx);
                    }
                }
            }
            grouped_indices.extend(i..i + run_len);
            if let Some(loose_indices) = attached_loose {
                for &idx in loose_indices {
                    if idx >= i + run_len && !emitted[idx] {
                        grouped_indices.push(idx);
                    }
                }
            }
            ops.push(FormatOp::OpenSlot {
                name: slot_name,
                indent: child_indent,
            });
            for idx in grouped_indices {
                emitted[idx] = true;
                if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                    ops.push(FormatOp::Node {
                        node: slot_child,
                        indent: child_indent + 1,
                        enclosing_slot: Some(slot_name),
                    });
                }
            }
            ops.push(FormatOp::CloseBlock {
                indent: child_indent,
            });
            i += run_len;
            continue;
        }

        let Some(child) = ctx.doc.nodes.get(&node.children[i]) else {
            emitted[i] = true;
            i += 1;
            continue;
        };
        if let Some(slot_name) = child.slot_name.as_deref().filter(|_| !as_written) {
            if node.kind == NodeKind::Instance {
                if target_fill_for_loose.contains_key(slot_name) {
                    i += 1;
                    continue;
                }
                let grouped_indices: Vec<usize> = loose_by_slot
                    .get(slot_name)
                    .map(|indices| {
                        indices
                            .iter()
                            .copied()
                            .filter(|&idx| !emitted[idx])
                            .collect()
                    })
                    .unwrap_or_default();
                let grouped_indices = if grouped_indices.is_empty() {
                    vec![i]
                } else {
                    grouped_indices
                };
                ops.push(FormatOp::OpenSlot {
                    name: slot_name,
                    indent: child_indent,
                });
                for idx in grouped_indices {
                    emitted[idx] = true;
                    if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                        ops.push(FormatOp::Node {
                            node: slot_child,
                            indent: child_indent + 1,
                            enclosing_slot: Some(slot_name),
                        });
                    }
                }
                ops.push(FormatOp::CloseBlock {
                    indent: child_indent,
                });
                i += 1;
            } else {
                let mut grouped_indices = vec![i];
                let mut j = i + 1;
                while j < node.children.len() {
                    if !emitted[j]
                        && !explicit_claimed[j]
                        && ctx
                            .doc
                            .nodes
                            .get(&node.children[j])
                            .and_then(|c| c.slot_name.as_deref())
                            == Some(slot_name)
                    {
                        grouped_indices.push(j);
                        j += 1;
                    } else {
                        break;
                    }
                }
                ops.push(FormatOp::OpenSlot {
                    name: slot_name,
                    indent: child_indent,
                });
                for idx in grouped_indices {
                    emitted[idx] = true;
                    if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                        ops.push(FormatOp::Node {
                            node: slot_child,
                            indent: child_indent + 1,
                            enclosing_slot: Some(slot_name),
                        });
                    }
                }
                ops.push(FormatOp::CloseBlock {
                    indent: child_indent,
                });
                i = j;
            }
        } else {
            emitted[i] = true;
            ops.push(FormatOp::Node {
                node: child,
                indent: child_indent,
                enclosing_slot: None,
            });
            i += 1;
        }
    }
    for empty in &node_slots[slot_cursor..] {
        if empty.default_children.is_empty() {
            ops.push(FormatOp::EmptySlot {
                name: empty.name.as_str(),
                indent: child_indent,
            });
        }
    }
    for (k, empty) in node_slot_fills[fill_cursor..].iter().enumerate() {
        emit_empty_fill(ops, &mut emitted, fill_cursor + k, empty);
    }
}
