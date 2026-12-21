use std::fmt::Write as _;

use crate::ir::{LayoutMode, NodeKind, NodeRecord, OccurrenceId, SizingMode};

use super::gpui::{
    child_relative_offset, escape_string_literal, fmt_num, format_layout_summary,
    has_positioned_child, sanitize_line_comment, to_pascal_ident, write_header_comments,
};
use super::resolve::{
    format_color_spec, has_any_padding, has_any_radius, is_uniform_padding, resolve_fill_color,
    resolve_font_size_token, resolve_gap_token, resolve_height_token, resolve_padding_token,
    resolve_radius_token, resolve_stroke, resolve_text_color, resolve_width_token,
};
use super::{EmitCtx, RenderNode};

fn escape_kotlin_string_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

pub(super) fn emit_swiftui(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let view_name = to_pascal_ident(&root.node.name, &root.source_node_id);
    let _ = writeln!(out, "struct {view_name}: View {{");
    out.push_str("    var body: some View {\n");
    if !root.node.visible {
        let _ = writeln!(
            out,
            "        // hidden: {}",
            sanitize_line_comment(&root.key)
        );
        out.push_str("        EmptyView()\n");
    } else {
        emit_swiftui_node(&mut out, root, ctx, 2, None);
    }
    out.push_str("    }\n");
    out.push('}');
    out
}

fn emit_swiftui_node(
    out: &mut String,
    rnode: &RenderNode,
    ctx: &mut EmitCtx<'_>,
    depth: usize,
    parent_offset: Option<(f32, f32)>,
) {
    let indent = "    ".repeat(depth);
    let node = &rnode.node;
    let occ_id = OccurrenceId::new(rnode.key.as_str());
    if !node.visible {
        let _ = writeln!(
            out,
            "{indent}// hidden: {}",
            sanitize_line_comment(&rnode.key)
        );
        return;
    }
    if let Some(entry) = ctx.node_code_connect(rnode) {
        let _ = writeln!(
            out,
            "{indent}// code-connect: {} ({})",
            sanitize_line_comment(&entry.component_name),
            sanitize_line_comment(&entry.source)
        );
    }
    let _ = writeln!(
        out,
        "{indent}// layout: {}",
        format_layout_summary(&rnode.layout)
    );

    if node.kind == NodeKind::Text {
        if let Some(text) = &node.text {
            let _ = writeln!(
                out,
                "{indent}Text(\"{}\")",
                escape_string_literal(&text.content)
            );
            let weight = if text.default_style.font.weight >= 600 {
                ".semibold"
            } else {
                ".regular"
            };
            let size_expr = if let Some((key, tok)) = resolve_font_size_token(node) {
                ctx.format_dim_token_and_record(&occ_id, key, tok)
            } else {
                fmt_num(text.default_style.font_size)
            };
            let _ = writeln!(
                out,
                "{indent}    .font(.system(size: {size_expr}, weight: {weight}))"
            );
            if let Some(spec) = resolve_text_color(&occ_id, node, ctx.doc, ctx.resolved) {
                let expr = format_color_spec(ctx, &occ_id, &spec);
                let _ = writeln!(out, "{indent}    .foregroundStyle({expr})");
            }
            if let Some((dx, dy)) = parent_offset {
                let _ = writeln!(
                    out,
                    "{indent}    .offset(x: {}, y: {})",
                    fmt_num(dx),
                    fmt_num(dy)
                );
            }
        }
        return;
    }

    let container = match node.auto_layout.as_ref().map(|al| al.mode) {
        Some(LayoutMode::Vertical) => "VStack",
        Some(LayoutMode::Horizontal) => "HStack",
        _ => "ZStack",
    };

    if rnode.children.is_empty() && has_any_radius(node.corner_radii) {
        if let Some((key, tok)) = resolve_radius_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            let _ = writeln!(out, "{indent}RoundedRectangle(cornerRadius: {expr})");
        } else {
            let _ = writeln!(
                out,
                "{indent}RoundedRectangle(cornerRadius: {})",
                fmt_num(node.corner_radii.top_left)
            );
        }
        if let Some(spec) = resolve_fill_color(&occ_id, node, ctx.doc, ctx.resolved) {
            let expr = format_color_spec(ctx, &occ_id, &spec);
            let _ = writeln!(out, "{indent}    .fill({expr})");
        }
        emit_swiftui_size_and_effects(out, &occ_id, node, ctx, depth + 1, false, parent_offset);
        return;
    }

    let mut args = Vec::new();
    if container == "ZStack" && has_positioned_child(rnode) {
        args.push("alignment: .topLeading".to_owned());
    }
    if let Some(al) = &node.auto_layout
        && matches!(al.mode, LayoutMode::Vertical | LayoutMode::Horizontal)
    {
        if let Some((key, tok)) = resolve_gap_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            args.push(format!("spacing: {expr}"));
        } else if al.gap > 0.0 {
            args.push(format!("spacing: {}", fmt_num(al.gap)));
        }
    }
    if args.is_empty() {
        let _ = writeln!(out, "{indent}{container} {{");
    } else {
        let _ = writeln!(out, "{indent}{container}({}) {{", args.join(", "));
    }
    for child in &rnode.children {
        let offset = child_relative_offset(rnode, child);
        emit_swiftui_node(out, child, ctx, depth + 1, offset);
    }
    let _ = writeln!(out, "{indent}}}");

    if let Some(al) = &node.auto_layout {
        if let Some((key, tok)) = resolve_padding_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            let _ = writeln!(out, "{indent}.padding({expr})");
        } else if has_any_padding(al.padding) {
            let p = al.padding;
            if is_uniform_padding(p) {
                let _ = writeln!(out, "{indent}.padding({})", fmt_num(p.top));
            } else {
                let _ = writeln!(
                    out,
                    "{indent}.padding(EdgeInsets(top: {}, leading: {}, bottom: {}, trailing: {}))",
                    fmt_num(p.top),
                    fmt_num(p.left),
                    fmt_num(p.bottom),
                    fmt_num(p.right)
                );
            }
        }
    }
    emit_swiftui_size_and_effects(out, &occ_id, node, ctx, depth, true, parent_offset);
}

fn emit_swiftui_size_and_effects(
    out: &mut String,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    ctx: &mut EmitCtx<'_>,
    depth: usize,
    emit_background: bool,
    parent_offset: Option<(f32, f32)>,
) {
    let indent = "    ".repeat(depth);
    let mut frame_args = Vec::new();
    if let Some((key, tok)) = resolve_width_token(node) {
        let expr = ctx.format_dim_token_and_record(occ_id, key, tok);
        frame_args.push(format!("width: {expr}"));
    } else if node.layout_sizing_h == SizingMode::Fill {
        frame_args.push("maxWidth: .infinity".to_owned());
    } else if node.width > 0.0 {
        frame_args.push(format!("width: {}", fmt_num(node.width)));
    }
    if let Some((key, tok)) = resolve_height_token(node) {
        let expr = ctx.format_dim_token_and_record(occ_id, key, tok);
        frame_args.push(format!("height: {expr}"));
    } else if node.layout_sizing_v == SizingMode::Fill {
        frame_args.push("maxHeight: .infinity".to_owned());
    } else if node.height > 0.0 {
        frame_args.push(format!("height: {}", fmt_num(node.height)));
    }
    if !frame_args.is_empty() {
        let _ = writeln!(out, "{indent}.frame({})", frame_args.join(", "));
    }
    if emit_background && let Some(spec) = resolve_fill_color(occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, occ_id, &spec);
        let _ = writeln!(out, "{indent}.background({expr})");
    }
    if emit_background {
        if let Some((key, tok)) = resolve_radius_token(node) {
            let expr = ctx.format_dim_token_and_record(occ_id, key, tok);
            let _ = writeln!(
                out,
                "{indent}.clipShape(RoundedRectangle(cornerRadius: {expr}))"
            );
        } else if has_any_radius(node.corner_radii) {
            let _ = writeln!(
                out,
                "{indent}.clipShape(RoundedRectangle(cornerRadius: {}))",
                fmt_num(node.corner_radii.top_left)
            );
        }
    }
    if let Some((weight, spec)) = resolve_stroke(occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, occ_id, &spec);
        let radius_expr = if let Some((key, tok)) = resolve_radius_token(node) {
            ctx.format_dim_token_and_record(occ_id, key, tok)
        } else {
            fmt_num(node.corner_radii.top_left)
        };
        let _ = writeln!(
            out,
            "{indent}.overlay(RoundedRectangle(cornerRadius: {radius_expr}).stroke({expr}, lineWidth: {}))",
            fmt_num(weight)
        );
    }
    if node.opacity < 1.0 {
        let _ = writeln!(out, "{indent}.opacity({})", fmt_num(node.opacity));
    }
    if let Some((dx, dy)) = parent_offset {
        let _ = writeln!(
            out,
            "{indent}.offset(x: {}, y: {})",
            fmt_num(dx),
            fmt_num(dy)
        );
    }
}

pub(super) fn emit_kotlin_compose(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let fn_name = to_pascal_ident(&root.node.name, &root.source_node_id);
    out.push_str("@Composable\n");
    let _ = writeln!(out, "fun {fn_name}() {{");
    emit_compose_node(&mut out, root, ctx, 1, None);
    out.push('}');
    out
}

fn emit_compose_node(
    out: &mut String,
    rnode: &RenderNode,
    ctx: &mut EmitCtx<'_>,
    depth: usize,
    parent_offset: Option<(f32, f32)>,
) {
    let indent = "    ".repeat(depth);
    let node = &rnode.node;
    let occ_id = OccurrenceId::new(rnode.key.as_str());
    if !node.visible {
        let _ = writeln!(
            out,
            "{indent}// hidden: {}",
            sanitize_line_comment(&rnode.key)
        );
        return;
    }
    if let Some(entry) = ctx.node_code_connect(rnode) {
        let _ = writeln!(
            out,
            "{indent}// code-connect: {} ({})",
            sanitize_line_comment(&entry.component_name),
            sanitize_line_comment(&entry.source)
        );
    }
    let _ = writeln!(
        out,
        "{indent}// layout: {}",
        format_layout_summary(&rnode.layout)
    );

    if node.kind == NodeKind::Text {
        if let Some(text) = &node.text {
            let mut args = vec![format!(
                "text = \"{}\"",
                escape_kotlin_string_literal(&text.content)
            )];
            if let Some(spec) = resolve_text_color(&occ_id, node, ctx.doc, ctx.resolved) {
                let expr = format_color_spec(ctx, &occ_id, &spec);
                args.push(format!("color = {expr}"));
            }
            if let Some((key, tok)) = resolve_font_size_token(node) {
                let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
                args.push(format!("fontSize = {expr}"));
            } else {
                args.push(format!(
                    "fontSize = {}.sp",
                    fmt_num(text.default_style.font_size)
                ));
            }
            if text.default_style.font.weight >= 600 {
                args.push("fontWeight = FontWeight.SemiBold".to_owned());
            }
            if let Some((dx, dy)) = parent_offset {
                args.push(format!(
                    "modifier = Modifier.offset(x = {}.dp, y = {}.dp)",
                    fmt_num(dx),
                    fmt_num(dy)
                ));
            }
            let _ = writeln!(out, "{indent}Text({})", args.join(", "));
        }
        return;
    }

    let container = match node.auto_layout.as_ref().map(|al| al.mode) {
        Some(LayoutMode::Vertical) => "Column",
        Some(LayoutMode::Horizontal) => "Row",
        _ => "Box",
    };

    let mut modifiers = Vec::new();
    if let Some((dx, dy)) = parent_offset {
        modifiers.push(format!(
            ".offset(x = {}.dp, y = {}.dp)",
            fmt_num(dx),
            fmt_num(dy)
        ));
    }
    if let Some((key, tok)) = resolve_width_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        modifiers.push(format!(".width({expr})"));
    } else if node.layout_sizing_h == SizingMode::Fill {
        modifiers.push(".fillMaxWidth()".to_owned());
    } else if node.width > 0.0 {
        modifiers.push(format!(".width({}.dp)", fmt_num(node.width)));
    }
    if let Some((key, tok)) = resolve_height_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        modifiers.push(format!(".height({expr})"));
    } else if node.layout_sizing_v == SizingMode::Fill {
        modifiers.push(".fillMaxHeight()".to_owned());
    } else if node.height > 0.0 {
        modifiers.push(format!(".height({}.dp)", fmt_num(node.height)));
    }

    let shape_expr = if let Some((key, tok)) = resolve_radius_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        Some(format!("RoundedCornerShape({expr})"))
    } else if has_any_radius(node.corner_radii) {
        Some(format!(
            "RoundedCornerShape({}.dp)",
            fmt_num(node.corner_radii.top_left)
        ))
    } else {
        None
    };

    if let Some(spec) = resolve_fill_color(&occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, &occ_id, &spec);
        if let Some(shape) = &shape_expr {
            modifiers.push(format!(".background({expr}, {shape})"));
        } else {
            modifiers.push(format!(".background({expr})"));
        }
    }
    if let Some((weight, spec)) = resolve_stroke(&occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, &occ_id, &spec);
        if let Some(shape) = &shape_expr {
            modifiers.push(format!(".border({}.dp, {expr}, {shape})", fmt_num(weight)));
        } else {
            modifiers.push(format!(".border({}.dp, {expr})", fmt_num(weight)));
        }
    }
    if let Some(al) = &node.auto_layout {
        if let Some((key, tok)) = resolve_padding_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            modifiers.push(format!(".padding({expr})"));
        } else if has_any_padding(al.padding) {
            let p = al.padding;
            if is_uniform_padding(p) {
                modifiers.push(format!(".padding({}.dp)", fmt_num(p.top)));
            } else {
                modifiers.push(format!(
                    ".padding(start = {}.dp, top = {}.dp, end = {}.dp, bottom = {}.dp)",
                    fmt_num(p.left),
                    fmt_num(p.top),
                    fmt_num(p.right),
                    fmt_num(p.bottom)
                ));
            }
        }
    }
    if node.opacity < 1.0 {
        modifiers.push(format!(".alpha({}f)", fmt_num(node.opacity)));
    }

    let mut params = Vec::new();
    if let Some(al) = &node.auto_layout {
        match al.mode {
            LayoutMode::Vertical => {
                if let Some((key, tok)) = resolve_gap_token(node) {
                    let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
                    params.push(format!(
                        "verticalArrangement = Arrangement.spacedBy({expr})"
                    ));
                } else if al.gap > 0.0 {
                    params.push(format!(
                        "verticalArrangement = Arrangement.spacedBy({}.dp)",
                        fmt_num(al.gap)
                    ));
                }
            }
            LayoutMode::Horizontal => {
                if let Some((key, tok)) = resolve_gap_token(node) {
                    let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
                    params.push(format!(
                        "horizontalArrangement = Arrangement.spacedBy({expr})"
                    ));
                } else if al.gap > 0.0 {
                    params.push(format!(
                        "horizontalArrangement = Arrangement.spacedBy({}.dp)",
                        fmt_num(al.gap)
                    ));
                }
            }
            _ => {}
        }
    }
    if !modifiers.is_empty() {
        params.push(format!("modifier = Modifier{}", modifiers.join("")));
    }

    if rnode.children.is_empty() {
        let _ = writeln!(out, "{indent}{container}({})", params.join(", "));
    } else {
        let _ = writeln!(out, "{indent}{container}({}) {{", params.join(", "));
        for child in &rnode.children {
            let offset = child_relative_offset(rnode, child);
            emit_compose_node(out, child, ctx, depth + 1, offset);
        }
        let _ = writeln!(out, "{indent}}}");
    }
}
