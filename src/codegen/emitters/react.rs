use std::fmt::Write as _;

use crate::ir::{Align, Justify, LayoutMode, NodeKind, OccurrenceId, SizingMode, TextAlign};

use super::gpui::{
    child_relative_offset, escape_string_literal, fmt_num, format_layout_summary,
    has_positioned_child, sanitize_line_comment, to_pascal_ident, write_header_comments,
};
use super::resolve::{
    format_color_spec, has_any_padding, has_any_radius, is_axis_padding, is_uniform_padding,
    is_uniform_radii, resolve_fill_color, resolve_font_size_token, resolve_gap_token,
    resolve_height_token, resolve_padding_token, resolve_radius_token, resolve_stroke,
    resolve_text_color, resolve_width_token,
};
use super::{EmitCtx, RenderNode};

fn format_jsx_text(raw: &str) -> String {
    if raw
        .chars()
        .any(|c| matches!(c, '{' | '}' | '<' | '>' | '&' | '\n' | '\r'))
    {
        format!("{{\"{}\"}}", escape_string_literal(raw))
    } else {
        raw.to_owned()
    }
}

fn sanitize_jsx_comment(raw: &str) -> String {
    sanitize_line_comment(raw)
        .replace("*/", "*\\/")
        .replace("/*", "/\\*")
}

pub(super) fn emit_react_tailwind(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let component = to_pascal_ident(&root.node.name, &root.source_node_id);
    let _ = writeln!(out, "export function {component}() {{");
    let _ = writeln!(out, "  // layout: {}", format_layout_summary(&root.layout));
    if !root.node.visible {
        let _ = writeln!(out, "  // hidden: {}", sanitize_line_comment(&root.key));
        out.push_str("  return null;\n");
        out.push('}');
        return out;
    }
    out.push_str("  return (\n");
    emit_react_node(&mut out, root, ctx, 2, true, None);
    out.push_str("  );\n");
    out.push('}');
    out
}

fn emit_react_node(
    out: &mut String,
    rnode: &RenderNode,
    ctx: &mut EmitCtx<'_>,
    depth: usize,
    is_root: bool,
    parent_offset: Option<(f32, f32)>,
) {
    let indent = "  ".repeat(depth);
    let node = &rnode.node;
    let occ_id = OccurrenceId::new(rnode.key.as_str());
    if !node.visible {
        if !is_root {
            let _ = writeln!(
                out,
                "{indent}{{/* hidden: {} */}}",
                sanitize_jsx_comment(&rnode.key)
            );
        }
        return;
    }
    if !is_root {
        if let Some(entry) = ctx.node_code_connect(rnode) {
            let _ = writeln!(
                out,
                "{indent}{{/* code-connect: {} ({}) */}}",
                sanitize_jsx_comment(&entry.component_name),
                sanitize_jsx_comment(&entry.source)
            );
        }
        let _ = writeln!(
            out,
            "{indent}{{/* layout: {} */}}",
            format_layout_summary(&rnode.layout)
        );
    }

    let mut classes = Vec::new();
    if let Some((dx, dy)) = parent_offset {
        classes.push("absolute".to_owned());
        classes.push(format!("left-[{}px]", fmt_num(dx)));
        classes.push(format!("top-[{}px]", fmt_num(dy)));
    } else if node.kind != NodeKind::Text && has_positioned_child(rnode) {
        classes.push("relative".to_owned());
    }
    if let Some(al) = &node.auto_layout {
        match al.mode {
            LayoutMode::Horizontal => {
                classes.push("flex".to_owned());
                classes.push("flex-row".to_owned());
            }
            LayoutMode::Vertical => {
                classes.push("flex".to_owned());
                classes.push("flex-col".to_owned());
            }
            LayoutMode::Grid => {
                classes.push("grid".to_owned());
            }
            LayoutMode::None => {}
        }
        if al.wrap {
            classes.push("flex-wrap".to_owned());
        }
        match al.justify {
            Justify::Start => {}
            Justify::Center => classes.push("justify-center".to_owned()),
            Justify::End => classes.push("justify-end".to_owned()),
            Justify::SpaceBetween => classes.push("justify-between".to_owned()),
            Justify::SpaceAround => classes.push("justify-around".to_owned()),
            Justify::SpaceEvenly => classes.push("justify-evenly".to_owned()),
        }
        match al.align_items {
            Align::Start | Align::SpaceBetween => {}
            Align::Center => classes.push("items-center".to_owned()),
            Align::End => classes.push("items-end".to_owned()),
            Align::Stretch => classes.push("items-stretch".to_owned()),
            Align::Baseline => classes.push("items-baseline".to_owned()),
        }
        if let Some((key, tok)) = resolve_gap_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            classes.push(format!("gap-[{expr}]"));
        } else if al.gap > 0.0 {
            classes.push(format!("gap-[{}px]", fmt_num(al.gap)));
        }
        if let Some((key, tok)) = resolve_padding_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            classes.push(format!("p-[{expr}]"));
        } else if has_any_padding(al.padding) {
            let p = al.padding;
            if is_uniform_padding(p) {
                classes.push(format!("p-[{}px]", fmt_num(p.top)));
            } else if is_axis_padding(p) {
                classes.push(format!("px-[{}px]", fmt_num(p.left)));
                classes.push(format!("py-[{}px]", fmt_num(p.top)));
            } else {
                classes.push(format!(
                    "pt-[{}px] pr-[{}px] pb-[{}px] pl-[{}px]",
                    fmt_num(p.top),
                    fmt_num(p.right),
                    fmt_num(p.bottom),
                    fmt_num(p.left)
                ));
            }
        }
    }

    if let Some((key, tok)) = resolve_width_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        classes.push(format!("w-[{expr}]"));
    } else if node.layout_sizing_h == SizingMode::Fill {
        classes.push("w-full".to_owned());
    } else if node.width > 0.0 {
        classes.push(format!("w-[{}px]", fmt_num(node.width)));
    }

    if let Some((key, tok)) = resolve_height_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        classes.push(format!("h-[{expr}]"));
    } else if node.layout_sizing_v == SizingMode::Fill {
        classes.push("h-full".to_owned());
    } else if node.height > 0.0 {
        classes.push(format!("h-[{}px]", fmt_num(node.height)));
    }

    if node.clips_content {
        classes.push("overflow-hidden".to_owned());
    }
    if node.opacity < 1.0 {
        classes.push(format!("opacity-[{}]", fmt_num(node.opacity)));
    }

    if node.kind == NodeKind::Text {
        if let Some(spec) = resolve_text_color(&occ_id, node, ctx.doc, ctx.resolved) {
            let expr = format_color_spec(ctx, &occ_id, &spec);
            classes.push(format!("text-[{expr}]"));
        }
        if let Some(text) = &node.text {
            if let Some((key, tok)) = resolve_font_size_token(node) {
                let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
                classes.push(format!("text-[length:{expr}]"));
            } else {
                classes.push(format!(
                    "text-[{}px]",
                    fmt_num(text.default_style.font_size)
                ));
            }
            if text.default_style.font.weight >= 600 {
                classes.push("font-semibold".to_owned());
            }
            match text.align {
                TextAlign::Left => {}
                TextAlign::Center => classes.push("text-center".to_owned()),
                TextAlign::Right => classes.push("text-right".to_owned()),
                TextAlign::Justified => classes.push("text-justify".to_owned()),
            }
            let _ = writeln!(
                out,
                "{indent}<span data-node-id=\"{}\" className=\"{}\">{}</span>",
                escape_string_literal(&rnode.key),
                classes.join(" "),
                format_jsx_text(&text.content)
            );
        } else {
            let _ = writeln!(
                out,
                "{indent}<span data-node-id=\"{}\" className=\"{}\" />",
                escape_string_literal(&rnode.key),
                classes.join(" ")
            );
        }
        return;
    }

    if let Some(spec) = resolve_fill_color(&occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, &occ_id, &spec);
        classes.push(format!("bg-[{expr}]"));
    }

    if let Some((weight, spec)) = resolve_stroke(&occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, &occ_id, &spec);
        if (weight - 1.0).abs() < 1e-4 {
            classes.push("border".to_owned());
        } else if weight > 0.0 {
            classes.push(format!("border-[{}px]", fmt_num(weight)));
        }
        classes.push(format!("border-[{expr}]"));
    }

    if let Some((key, tok)) = resolve_radius_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        classes.push(format!("rounded-[{expr}]"));
    } else if has_any_radius(node.corner_radii) {
        let r = node.corner_radii;
        if is_uniform_radii(r) {
            classes.push(format!("rounded-[{}px]", fmt_num(r.top_left)));
        } else {
            classes.push(format!("rounded-tl-[{}px]", fmt_num(r.top_left)));
            classes.push(format!("rounded-tr-[{}px]", fmt_num(r.top_right)));
            classes.push(format!("rounded-br-[{}px]", fmt_num(r.bottom_right)));
            classes.push(format!("rounded-bl-[{}px]", fmt_num(r.bottom_left)));
        }
    }

    if rnode.children.is_empty() {
        let _ = writeln!(
            out,
            "{indent}<div data-node-id=\"{}\" className=\"{}\" />",
            escape_string_literal(&rnode.key),
            classes.join(" ")
        );
    } else {
        let _ = writeln!(
            out,
            "{indent}<div data-node-id=\"{}\" className=\"{}\">",
            escape_string_literal(&rnode.key),
            classes.join(" ")
        );
        for child in &rnode.children {
            let offset = child_relative_offset(rnode, child);
            emit_react_node(out, child, ctx, depth + 1, false, offset);
        }
        let _ = writeln!(out, "{indent}</div>");
    }
}
