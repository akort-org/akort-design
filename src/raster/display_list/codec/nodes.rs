//! Encoding and decoding of node provenance marks and the skippable node-details section.

use super::node_details::{
    decode_node_details, encode_node_details, read_node_kind, write_node_kind,
};
use super::wire::{Reader, Writer, read_transform, write_transform};
use super::{ListDecodeError, ListEncodeError};
use crate::error::DesignError;
use crate::ir::{NodeDetails, NodeId, OccurrenceId};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::charge::{budget_overflow_err, slot_bytes};
use crate::raster::display_list::provenance::{MarkedNode, NodeFacts, NodeMark, NodeMarks};
use crate::raster::display_list::{
    ClipOwner, ClipScope, DisplayList, NodeProvenance, NodesLost, PaintCmd,
};

enum EncodedMark<'a> {
    Subtree {
        node: Option<&'a NodeProvenance>,
        inlined: Option<&'a NodeProvenance>,
    },
    Mask(Option<(&'a OccurrenceId, &'a NodeId)>),
}

fn collect_marks(list: &DisplayList) -> Result<Option<Vec<EncodedMark<'_>>>, ListEncodeError> {
    if let Some(lost) = list.nodes_lost() {
        return Err(ListEncodeError::NoNodes(lost.clone()));
    }
    let nodes = list.nodes();
    let scopes = list.clip_scopes();
    let details = list.node_details();
    if !details.is_empty() && details.len() != nodes.len() {
        return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
    }
    let has_scopes_in_cmds = list.commands.iter().any(|cmd| {
        matches!(
            cmd,
            PaintCmd::PushClip {
                path: _,
                fill_rule: _,
                transform: _,
                inverted: _,
            } | PaintCmd::PushMaskGroup {
                kind: _,
                vector_mask: _,
            }
        )
    });
    if nodes.is_empty() && scopes.is_empty() && has_scopes_in_cmds {
        // List was built with `NodeMarks::off()` (no table).
        return Ok(None);
    }

    let mut marks = Vec::new();
    let mut node_idx = 0_usize;
    let mut scope_idx = 0_usize;

    for (at, cmd) in list.commands.iter().enumerate() {
        let Ok(at_u32) = u32::try_from(at) else {
            return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
        };
        match cmd {
            PaintCmd::BeginSubtree {
                cull_bounds: _,
                end_index,
            } => {
                let Some(range_end) = end_index.checked_add(1) else {
                    return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
                };
                let expected = at_u32..range_end;
                let node = nodes
                    .get(node_idx)
                    .filter(|row| row.commands == expected && !row.is_inlined);
                if node.is_some() {
                    node_idx += 1;
                }
                let inlined = nodes
                    .get(node_idx)
                    .filter(|row| row.commands == expected && row.is_inlined);
                if inlined.is_some() {
                    node_idx += 1;
                }
                marks.push(EncodedMark::Subtree { node, inlined });
            }
            PaintCmd::PushClip {
                path: _,
                fill_rule: _,
                transform: _,
                inverted: _,
            } => {
                let Some(scope) = scopes.get(scope_idx) else {
                    return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
                };
                if scope.command != at_u32 {
                    return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
                }
                scope_idx += 1;
            }
            PaintCmd::PushMaskGroup {
                kind: _,
                vector_mask: _,
            } => {
                let Some(scope) = scopes.get(scope_idx) else {
                    return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
                };
                let ClipScope {
                    command,
                    content: _,
                    kind: _,
                    parent: _,
                    owner,
                } = scope;
                if *command != at_u32 {
                    return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
                }
                let source = match owner {
                    ClipOwner::Mask {
                        occurrence_id,
                        node_id,
                    } => Some((occurrence_id, node_id)),
                    ClipOwner::Unknown => None,
                    ClipOwner::Node(_) => {
                        return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
                    }
                };
                scope_idx += 1;
                marks.push(EncodedMark::Mask(source));
            }
            PaintCmd::EndSubtree
            | PaintCmd::FillPath {
                path: _,
                fill_rule: _,
                transform: _,
                node_size: _,
                paint: _,
                blend_mode: _,
                opacity: _,
            }
            | PaintCmd::StrokePath {
                path: _,
                fill_rule: _,
                transform: _,
                node_size: _,
                stroke: _,
                paint: _,
                blend_mode: _,
                opacity: _,
            }
            | PaintCmd::PopClip
            | PaintCmd::PushIsolatedLayer {
                opacity: _,
                blend_mode: _,
                layer_blur_radius: _,
                bg_blurs: _,
                bounds_hint: _,
            }
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer {
                opacity: _,
                roi_scene_bounds: _,
            }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::BackgroundBlur {
                spec: _,
                opacity: _,
            }
            | PaintCmd::Glass {
                spec: _,
                opacity: _,
            }
            | PaintCmd::ApplyNoise { spec: _ }
            | PaintCmd::DropShadow {
                source: _,
                color: _,
                offset: _,
                radius: _,
                spread: _,
                show_behind_node: _,
                blend_mode: _,
                is_layered: _,
            }
            | PaintCmd::InnerShadow {
                source: _,
                color: _,
                offset: _,
                radius: _,
                spread: _,
                blend_mode: _,
            }
            | PaintCmd::FillBoolean {
                bool_id: _,
                transform: _,
                node_size: _,
                paint: _,
                blend_mode: _,
                opacity: _,
            }
            | PaintCmd::StrokeBoolean {
                bool_id: _,
                transform: _,
                node_size: _,
                weight: _,
                align: _,
                paint: _,
                blend_mode: _,
                opacity: _,
            }
            | PaintCmd::DrawSvgIcon {
                tinted_svg: _,
                transform: _,
                svg_size: _,
                node_size: _,
            }
            | PaintCmd::DrawInlineImage {
                image: _,
                transform: _,
                node_size: _,
                blend_mode: _,
                opacity: _,
            } => {}
        }
    }

    if node_idx != nodes.len() || scope_idx != scopes.len() {
        return Err(ListEncodeError::NoNodes(NodesLost::DoesNotFit));
    }
    Ok(Some(marks))
}

/// Encodes provenance marks followed by a length-prefixed node-details section that readers can skip.
pub(crate) fn encode_nodes(
    list: &DisplayList,
    out: &mut Writer<'_>,
) -> Result<(), ListEncodeError> {
    let Some(marks) = collect_marks(list)? else {
        out.write_u8(0)?;
        out.write_u32(0)?;
        return Ok(());
    };
    out.write_u8(1)?;
    out.write_len(marks.len())?;
    for mark in &marks {
        match mark {
            EncodedMark::Subtree { node, inlined } => {
                out.write_u8(0)?;
                out.write_opt(*node, |out, row| write_node_facts(out, row))?;
                out.write_opt(*inlined, |out, row| write_node_facts(out, row))?;
            }
            EncodedMark::Mask(source) => {
                out.write_u8(1)?;
                out.write_opt(source.as_ref(), |out, (occ, node)| {
                    out.write_str(occ.as_str())?;
                    out.write_str(node.as_str())
                })?;
            }
        }
    }

    // Separate length-prefixed details section so a provenance-only reader can skip it in O(1).
    let len_at = out.len();
    out.write_u32(0)?;
    let details = list.node_details();
    if !details.is_empty() {
        let start = out.len();
        out.write_len(details.len())?;
        for detail in details {
            encode_node_details(detail, out)?;
        }
        let byte_len = u32::try_from(out.len() - start).map_err(|_| ListEncodeError::TooLarge {
            limit: u32::MAX as usize,
        })?;
        out.patch_u32(len_at, byte_len)?;
    }
    Ok(())
}

/// Puts table and details on a decoded list; charged to `metadata`.
pub(crate) fn decode_nodes(
    list: &mut DisplayList,
    bytes: &[u8],
    metadata: &RequestMemoryBudget,
) -> Result<(), ListDecodeError> {
    decode_nodes_with_mode(list, bytes, metadata, true)
}

pub(super) fn decode_nodes_with_mode(
    list: &mut DisplayList,
    bytes: &[u8],
    metadata: &RequestMemoryBudget,
    include_details: bool,
) -> Result<(), ListDecodeError> {
    let mut r = Reader::new(bytes);
    let tag_at = r.pos();
    let has_table = match r.read_u8()? {
        0 => false,
        1 => true,
        _ => {
            return Err(ListDecodeError::Invalid {
                what: "nodes table flag",
                at: tag_at,
            });
        }
    };
    if !has_table {
        let details_len = r.read_u32()?;
        if details_len != 0 {
            return Err(ListDecodeError::Invalid {
                what: "details present without node table",
                at: r.pos(),
            });
        }
        r.finish()?;
        list.nodes = NodeMarks::off().into_nodes(&list.commands);
        return Ok(());
    }

    let mark_count = r.read_count(1)?;
    let mut scratch = metadata.try_reserve(0).map_err(ListDecodeError::Limit)?;
    grow_res(&mut scratch, slot_bytes::<NodeMark>(mark_count), metadata)?;
    let mut decoded_marks = Vec::with_capacity(mark_count);
    let mut node_total = 0_usize;

    for _ in 0..mark_count {
        let at = r.pos();
        match r.read_u8()? {
            0 => {
                let node = r.read_opt(|r| read_marked_node(r, metadata, &mut scratch))?;
                let inlined = r.read_opt(|r| {
                    grow_res(&mut scratch, Some(size_of::<MarkedNode>()), metadata)?;
                    read_marked_node(r, metadata, &mut scratch).map(Box::new)
                })?;
                node_total += usize::from(node.is_some()) + usize::from(inlined.is_some());
                decoded_marks.push(NodeMark::Subtree { node, inlined });
            }
            1 => {
                let source = r.read_opt(|r| {
                    let occ = read_meta_string(r, metadata, &mut scratch)?;
                    let node = read_meta_string(r, metadata, &mut scratch)?;
                    Ok((OccurrenceId::new(occ), NodeId::new(node)))
                })?;
                decoded_marks.push(NodeMark::Mask(source));
            }
            _ => {
                return Err(ListDecodeError::Invalid {
                    what: "NodeMark",
                    at,
                });
            }
        }
    }

    let details_len_at = r.pos();
    let details_byte_len = usize::try_from(r.read_u32()?)
        .map_err(|_| ListDecodeError::Truncated { at: details_len_at })?;
    let details_slice = r.read_bytes(details_byte_len)?;
    r.finish()?;

    if include_details && !details_slice.is_empty() {
        let mut dr = Reader::new(details_slice);
        let details_count = dr.read_count(1)?;
        if details_count != node_total {
            return Err(ListDecodeError::Invalid {
                what: "node details count does not match nodes",
                at: details_len_at,
            });
        }
        for mark in &mut decoded_marks {
            if let NodeMark::Subtree { node, inlined } = mark {
                if let Some(n) = node {
                    grow_res(&mut scratch, Some(size_of::<NodeDetails>()), metadata)?;
                    n.details = Some(Box::new(decode_node_details(
                        &mut dr,
                        metadata,
                        &mut scratch,
                    )?));
                }
                if let Some(child) = inlined {
                    grow_res(&mut scratch, Some(size_of::<NodeDetails>()), metadata)?;
                    child.details = Some(Box::new(decode_node_details(
                        &mut dr,
                        metadata,
                        &mut scratch,
                    )?));
                }
            }
        }
        dr.finish()?;
    }

    // Release temporary read reservation right before `NodeMarks` charges the exact same marks.
    drop(scratch);
    let mut marks = NodeMarks::new(metadata);
    for mark in decoded_marks {
        marks.push(mark);
    }
    let built = marks.into_nodes(&list.commands);
    let prev = std::mem::replace(&mut list.nodes, built);
    if let Some(lost) = list.nodes_lost().cloned() {
        list.nodes = prev;
        return Err(match lost {
            NodesLost::TooMuchMemory { limit } => {
                ListDecodeError::Limit(DesignError::LimitExceeded {
                    limit: "MAX_FRAME_METADATA_BYTES",
                    actual: limit.saturating_add(1) as u64,
                    max: limit as u64,
                })
            }
            NodesLost::DoesNotFit => ListDecodeError::Invalid {
                what: "node marks do not fit commands",
                at: bytes.len(),
            },
        });
    }
    Ok(())
}

pub(super) fn grow_res(
    res: &mut MemoryReservation,
    add: Option<usize>,
    budget: &RequestMemoryBudget,
) -> Result<(), ListDecodeError> {
    let add = add.ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(budget)))?;
    let next = res
        .bytes()
        .checked_add(add)
        .ok_or_else(|| ListDecodeError::Limit(budget_overflow_err(budget)))?;
    res.resize(next).map_err(ListDecodeError::Limit)
}

pub(super) fn read_meta_string(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<String, ListDecodeError> {
    let s = r.read_str_slice()?;
    grow_res(res, Some(s.len()), metadata)?;
    Ok(s.to_owned())
}

fn write_node_facts(out: &mut Writer<'_>, row: &NodeProvenance) -> Result<(), ListEncodeError> {
    let NodeProvenance {
        occurrence_id,
        node_id,
        kind,
        parent: _,
        commands: _,
        is_inlined: _,
        clip: _,
        transform,
        size,
        scene_bounds,
    } = row;
    out.write_str(occurrence_id.as_str())?;
    out.write_str(node_id.as_str())?;
    write_node_kind(out, *kind)?;
    write_transform(out, transform)?;
    out.write_f32_2(*size)?;
    out.write_f32_4(*scene_bounds)
}

fn read_marked_node(
    r: &mut Reader<'_>,
    metadata: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> Result<MarkedNode, ListDecodeError> {
    let occ = read_meta_string(r, metadata, res)?;
    let node = read_meta_string(r, metadata, res)?;
    let kind = read_node_kind(r)?;
    let transform = read_transform(r)?;
    let size = r.read_f32_2()?;
    let scene_bounds = r.read_f32_4()?;
    Ok(MarkedNode {
        facts: NodeFacts {
            occurrence_id: OccurrenceId::new(occ),
            node_id: NodeId::new(node),
            kind,
            transform,
            size,
            scene_bounds,
        },
        details: None,
    })
}
