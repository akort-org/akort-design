use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::ir::{
    NodeKind, NodeRecord, PaintKind, SlotFill, TextPaintSource, node_text_paint_source,
    normalize_f32,
};

use super::attrs::{format_node_body_directives, format_node_geometry_attrs, inline_solid_paint};
use super::module::{FormatCtx, format_radius_attrs, format_vector_attrs};
use super::tokens_styles::format_text_attrs;
use super::{
    escape_str, fmt_boolean_op, fmt_f32, format_token_shorthand, is_valid_ref_name, push_indent,
};

enum FormatOp<'a> {
    Node {
        node: &'a NodeRecord,
        indent: usize,
        enclosing_slot: Option<&'a str>,
    },
    OpenSlot {
        name: &'a str,
        indent: usize,
    },
    EmptySlot {
        name: &'a str,
        indent: usize,
    },
    CloseBlock {
        indent: usize,
    },
}

pub(super) fn format_node<'a>(
    out: &mut String,
    ctx: &FormatCtx<'a>,
    node: &'a NodeRecord,
    indent: usize,
    enclosing_slot: Option<&'a str>,
) {
    let mut stack = vec![FormatOp::Node {
        node,
        indent,
        enclosing_slot,
    }];
    let mut pending = Vec::new();
    while let Some(op) = stack.pop() {
        match op {
            FormatOp::Node {
                node,
                indent,
                enclosing_slot,
            } => {
                pending.clear();
                format_node_once(out, ctx, node, indent, enclosing_slot, &mut pending);
                stack.extend(pending.drain(..).rev());
            }
            FormatOp::OpenSlot { name, indent } => {
                push_indent(out, indent);
                let _ = writeln!(out, "slot \"{}\" {{", escape_str(name));
            }
            FormatOp::EmptySlot { name, indent } => {
                push_indent(out, indent);
                let _ = writeln!(out, "slot \"{}\"", escape_str(name));
            }
            FormatOp::CloseBlock { indent } => {
                push_indent(out, indent);
                out.push_str("}\n");
            }
        }
    }
}

fn format_node_once<'a>(
    out: &mut String,
    ctx: &FormatCtx<'a>,
    node: &'a NodeRecord,
    indent: usize,
    enclosing_slot: Option<&'a str>,
    ops: &mut Vec<FormatOp<'a>>,
) {
    push_indent(out, indent);
    let kw = node_keyword(node);
    let positional = node_positional_arg(node);
    if let Some(pos) = positional {
        let _ = write!(out, "{kw} \"{}\"", escape_str(pos));
    } else {
        out.push_str(kw);
    }

    if !node.id.as_str().is_empty() {
        let _ = write!(out, " id=\"{}\"", escape_str(node.id.as_str()));
    }

    match node.kind {
        NodeKind::Text | NodeKind::TextPath => {
            if Some(node.name.as_str()) != positional {
                let _ = write!(out, " name=\"{}\"", escape_str(&node.name));
            }
        }
        NodeKind::Icon => {
            if let Some(pos) = positional {
                if node.name != pos {
                    let _ = write!(out, " name=\"{}\"", escape_str(&node.name));
                }
            } else {
                if !node.name.is_empty() {
                    let _ = write!(out, " name=\"{}\"", escape_str(&node.name));
                }
                if node.icon_name.as_deref() == Some("") {
                    out.push_str(" icon=\"\"");
                }
            }
        }
        NodeKind::Image => {
            if let Some(pos) = positional {
                if node.name != pos {
                    let _ = write!(out, " name=\"{}\"", escape_str(&node.name));
                }
            } else {
                if !node.name.is_empty() {
                    let _ = write!(out, " name=\"{}\"", escape_str(&node.name));
                }
                if node.image_asset.as_deref() == Some("") {
                    out.push_str(" asset=\"\"");
                }
            }
        }
        NodeKind::Instance => {
            if let Some(comp_id) = &node.component_id {
                if comp_id.as_str().is_empty() {
                    if !node.name.is_empty() {
                        let _ = write!(out, " name=\"{}\"", escape_str(&node.name));
                    }
                    out.push_str(" component=\"\"");
                } else if comp_id.as_str() != node.name {
                    let _ = write!(out, " component=\"{}\"", escape_str(comp_id.as_str()));
                }
            } else if !node.name.is_empty() {
                let _ = write!(out, " name=\"{}\"", escape_str(&node.name));
            }
        }
        _ => {}
    }

    if let Some(op) = node.boolean_op {
        let _ = write!(out, " op={}", fmt_boolean_op(op));
    }
    if let Some(sides) = node.polygon_sides {
        if node.kind == NodeKind::Star {
            let _ = write!(out, " points={sides}");
        } else {
            let _ = write!(out, " sides={sides}");
        }
    }
    if let Some(inner) = node.star_inner_radius {
        let _ = write!(out, " inner-radius={}", fmt_f32(inner));
    }
    if let Some(arc) = node.ellipse_arc {
        let _ = write!(
            out,
            " arc=[{}, {}, {}]",
            fmt_f32(arc.start_angle),
            fmt_f32(arc.end_angle),
            fmt_f32(arc.inner_radius)
        );
    }
    if let Some(vec_data) = &node.vector {
        format_vector_attrs(out, vec_data);
    }

    let mut emitted_bindings: BTreeSet<&'a str> = BTreeSet::new();
    format_node_geometry_attrs(out, node, enclosing_slot, &mut emitted_bindings);

    let inline_fill = if node.fills.len() == 1 {
        let can_inline = match &node.fills[0].kind {
            PaintKind::Solid {
                token_ref: Some(tok),
                ..
            } => node.variable_bindings.fields.get("fill") == Some(tok),
            _ => true,
        };
        if can_inline {
            inline_solid_paint(&node.fills[0])
        } else {
            None
        }
    } else {
        None
    };
    if let Some(ref fill_expr) = inline_fill {
        let attr = if node.kind == NodeKind::Icon {
            "color"
        } else {
            "fill"
        };
        let _ = write!(out, " {attr}={fill_expr}");
        if let PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } = &node.fills[0].kind
            && node.variable_bindings.fields.get("fill") == Some(tok)
        {
            emitted_bindings.insert("fill");
        }
    }

    if node_text_paint_source(node) == TextPaintSource::NoFill {
        out.push_str(" fill=none");
    }

    format_radius_attrs(out, node, &mut emitted_bindings);

    if normalize_f32(node.corner_smoothing) != 0.0 {
        let _ = write!(out, " corner-smoothing={}", fmt_f32(node.corner_smoothing));
    }
    if let Some(sw) = node.stroke_weights {
        let _ = write!(
            out,
            " stroke-weights=[{}, {}, {}, {}]",
            fmt_f32(sw.top),
            fmt_f32(sw.right),
            fmt_f32(sw.bottom),
            fmt_f32(sw.left)
        );
    }
    if node
        .strokes
        .first()
        .is_none_or(|stroke| normalize_f32(stroke.weight) == 1.0)
    {
        format_token_shorthand(
            out,
            node,
            &mut emitted_bindings,
            "stroke-width",
            "stroke_weight",
        );
    }

    if let Some(text) = &node.text {
        format_text_attrs(out, text, node, &mut emitted_bindings);
    }

    let mut custom_style_refs = Vec::new();
    for (k, v) in &node.style_refs {
        if is_valid_ref_name(v) {
            match k.as_str() {
                "fill" if inline_fill.is_none() => {
                    let _ = write!(out, " fill=@{v}");
                }
                "stroke" => {
                    let _ = write!(out, " stroke=@{v}");
                }
                "text" => {
                    let _ = write!(out, " text-style=@{v}");
                }
                "effect" => {
                    let _ = write!(out, " effect=@{v}");
                }
                "grid" => {
                    let _ = write!(out, " grid=@{v}");
                }
                "style" => {
                    let _ = write!(out, " style=@{v}");
                }
                _ => custom_style_refs.push((k.as_str(), v.as_str())),
            }
        } else {
            custom_style_refs.push((k.as_str(), v.as_str()));
        }
    }

    let extra_fills = if inline_fill.is_some() {
        &[][..]
    } else {
        node.fills.as_slice()
    };

    let remaining_bindings: Vec<(&str, &str)> = node
        .variable_bindings
        .fields
        .iter()
        .filter(|(k, _)| !emitted_bindings.contains(k.as_str()))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let node_slots = ctx.slots.get(&node.id).map(Vec::as_slice).unwrap_or(&[]);
    let node_slot_fills = ctx
        .slot_fills
        .get(&node.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let text_runs = node.text.as_ref().map(|t| t.runs.as_slice()).unwrap_or(&[]);

    let has_body = !extra_fills.is_empty()
        || !node.strokes.is_empty()
        || node
            .vector
            .as_ref()
            .is_some_and(|data| !data.vertex_styles.is_empty())
        || !node.effects.is_empty()
        || !node.export_presets.is_empty()
        || node.guides.is_some()
        || node.stroke_look.is_some()
        || !node.pinned_modes.is_empty()
        || !custom_style_refs.is_empty()
        || !remaining_bindings.is_empty()
        || !node.component_props.is_empty()
        || !node.component_prop_refs.is_empty()
        || !node.instance_overrides.is_empty()
        || !text_runs.is_empty()
        || !node.children.is_empty()
        || !node_slots.is_empty()
        || !node_slot_fills.is_empty();

    if !has_body {
        out.push('\n');
        return;
    }

    out.push_str(" {\n");
    let child_indent = indent + 1;

    format_node_body_directives(
        out,
        node,
        extra_fills,
        &custom_style_refs,
        &remaining_bindings,
        text_runs,
        child_indent,
    );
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
        if let Some(slot_name) = child.slot_name.as_deref() {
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

    ops.push(FormatOp::CloseBlock { indent });
}

fn node_keyword(node: &NodeRecord) -> &'static str {
    match node.kind {
        NodeKind::Frame if node.is_artboard => "artboard",
        NodeKind::Frame | NodeKind::Document | NodeKind::Canvas => "frame",
        NodeKind::Section => "section",
        NodeKind::Group => "group",
        NodeKind::Rectangle => "rect",
        NodeKind::RoundedRectangle => "rounded-rect",
        NodeKind::Ellipse => "ellipse",
        NodeKind::Line => "line",
        NodeKind::Polygon => "polygon",
        NodeKind::Star => "star",
        NodeKind::Vector => "vector",
        NodeKind::BooleanOperation => "boolean",
        NodeKind::Text => "text",
        NodeKind::Component => "component",
        NodeKind::ComponentSet => "component-set",
        NodeKind::Instance => "instance",
        NodeKind::Icon => "icon",
        NodeKind::Image => "image",
        NodeKind::TextPath => "text-path",
        NodeKind::Slice => "slice",
    }
}

fn node_positional_arg(node: &NodeRecord) -> Option<&str> {
    match node.kind {
        NodeKind::Text | NodeKind::TextPath => Some(
            node.text
                .as_ref()
                .map(|t| t.content.as_str())
                .unwrap_or(node.name.as_str()),
        ),
        NodeKind::Icon => node.icon_name.as_deref().filter(|s| !s.is_empty()),
        NodeKind::Image => node.image_asset.as_deref().filter(|s| !s.is_empty()),
        NodeKind::Instance => node
            .component_id
            .as_ref()
            .is_some_and(|c| !c.as_str().is_empty())
            .then_some(node.name.as_str()),
        _ => Some(node.name.as_str()),
    }
}
