use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::ir::{
    NodeKind, NodeRecord, PaintKind, TextPaintSource, node_text_paint_source, normalize_f32,
};

use super::attrs::{format_node_body_directives, format_node_geometry_attrs, inline_solid_paint};
use super::module::{FormatCtx, format_radius_attrs, format_vector_attrs};
use super::slots::push_children;
use super::tokens_styles::format_text_attrs;
use super::{
    escape_str, fmt_boolean_op, fmt_f32, format_token_shorthand, is_valid_ref_name, push_indent,
};

pub(super) enum FormatOp<'a> {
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
        .filter(|(k, _)| !emitted_bindings.contains(k.as_str()) && !node.is_copied_binding(k))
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
    push_children(ops, ctx, node, child_indent);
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
