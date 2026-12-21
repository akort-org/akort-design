use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::codegen::code_connect::format_code_connect_label;
use crate::ir::{
    Align, CodeConnectEntry, Justify, LayoutBox, LayoutMode, NodeKind, NodeRecord, OccurrenceId,
    SizingMode, normalize_f32,
};

use super::resolve::{
    format_color_spec, has_any_padding, has_any_radius, is_axis_padding, is_uniform_padding,
    is_uniform_radii, resolve_fill_color, resolve_font_size_token, resolve_gap_token,
    resolve_height_token, resolve_padding_token, resolve_radius_token, resolve_stroke,
    resolve_text_color, resolve_width_token,
};
use super::{EmitCtx, RenderNode, TargetFramework};

fn token_parts(token: &str) -> Vec<String> {
    let stripped = token.strip_prefix('$').unwrap_or(token);
    stripped
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn format_token_ref(framework: TargetFramework, token: &str) -> String {
    let parts = token_parts(token);
    if parts.is_empty() {
        return match framework {
            TargetFramework::Gpui => "theme::TOKEN".to_owned(),
            TargetFramework::ReactTailwind => "var(--token)".to_owned(),
            TargetFramework::SwiftUi | TargetFramework::KotlinCompose => {
                "DesignTokens.token".to_owned()
            }
        };
    }

    match framework {
        TargetFramework::Gpui => {
            let mut joined = parts
                .iter()
                .map(|p| p.to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join("_");
            if joined.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                joined.insert_str(0, "T_");
            }
            format!("theme::{joined}")
        }
        TargetFramework::ReactTailwind => {
            let joined = parts
                .iter()
                .map(|p| p.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join("-");
            format!("var(--{joined})")
        }
        TargetFramework::SwiftUi | TargetFramework::KotlinCompose => {
            let mut ident = String::new();
            for (idx, part) in parts.iter().enumerate() {
                if idx == 0 {
                    ident.push_str(&part.to_ascii_lowercase());
                } else {
                    let mut chars = part.chars();
                    if let Some(first) = chars.next() {
                        ident.push(first.to_ascii_uppercase());
                        ident.push_str(&chars.as_str().to_ascii_lowercase());
                    }
                }
            }
            if ident.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                ident.insert(0, 't');
            }
            format!("DesignTokens.{ident}")
        }
    }
}

fn identifier_parts(raw: &str, fallback: &str) -> Vec<String> {
    let source = if raw.trim().is_empty() { fallback } else { raw };
    let mut parts = Vec::new();
    let mut current = String::new();
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            parts.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

fn is_rust_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "gen"
            | "macro"
            | "override"
            | "priv"
            | "try"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
    )
}

pub(super) fn to_pascal_ident(raw: &str, fallback: &str) -> String {
    let parts = identifier_parts(raw, fallback);
    if parts.is_empty() {
        return "DesignNode".to_owned();
    }
    let mut out = String::new();
    for part in parts {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.push_str(&chars.as_str().to_ascii_lowercase());
        }
    }
    if out.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        out.insert_str(0, "Node");
    }
    if out == "Self" {
        out.push_str("Node");
    }
    out
}

fn to_snake_ident(raw: &str, fallback: &str) -> String {
    let parts = identifier_parts(raw, fallback);
    if parts.is_empty() {
        return "design_node".to_owned();
    }
    let mut out = parts
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("_");
    if out.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        out.insert_str(0, "node_");
    }
    if is_rust_keyword(&out) {
        out.push_str("_node");
    }
    out
}

pub(super) fn fmt_num(value: f32) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let v = normalize_f32(value);
    if (v.round() - v).abs() < 1e-4 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

pub(super) fn escape_string_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

pub(super) fn format_layout_summary(layout: &LayoutBox) -> String {
    format!(
        "x={}, y={}, w={}, h={}",
        fmt_num(layout.x),
        fmt_num(layout.y),
        fmt_num(layout.width),
        fmt_num(layout.height)
    )
}

pub(super) fn sanitize_line_comment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\u{2028}' => out.push_str("\\u{2028}"),
            '\u{2029}' => out.push_str("\\u{2029}"),
            other => out.push(other),
        }
    }
    out
}

fn container_uses_absolute_children(node: &NodeRecord) -> bool {
    node.auto_layout
        .as_ref()
        .is_none_or(|al| al.mode == LayoutMode::None)
}

fn child_needs_absolute_placement(parent: &NodeRecord, child: &NodeRecord) -> bool {
    container_uses_absolute_children(parent) || child.layout_positioning_absolute
}

pub(super) fn child_relative_offset(parent: &RenderNode, child: &RenderNode) -> Option<(f32, f32)> {
    if child_needs_absolute_placement(&parent.node, &child.node) {
        let dx = normalize_f32(child.layout.x - parent.layout.x);
        let dy = normalize_f32(child.layout.y - parent.layout.y);
        Some((dx, dy))
    } else {
        None
    }
}

pub(super) fn has_positioned_child(rnode: &RenderNode) -> bool {
    rnode
        .children
        .iter()
        .any(|c| c.node.visible && child_needs_absolute_placement(&rnode.node, &c.node))
}

pub(super) fn write_header_comments(
    out: &mut String,
    root: &RenderNode,
    code_connect_hints: &BTreeMap<String, CodeConnectEntry>,
) {
    let _ = writeln!(
        out,
        "// node: {} | layout: {}",
        sanitize_line_comment(&root.key),
        format_layout_summary(&root.layout)
    );
    for (id, entry) in code_connect_hints {
        let _ = writeln!(
            out,
            "// code-connect: {} -> {} ({}) [{}]",
            sanitize_line_comment(id),
            sanitize_line_comment(&entry.component_name),
            sanitize_line_comment(&entry.source),
            sanitize_line_comment(format_code_connect_label(&entry.label))
        );
    }
}

pub(super) fn emit_gpui(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let fn_name = to_snake_ident(&root.node.name, &root.source_node_id);
    let _ = writeln!(out, "pub fn {fn_name}() -> impl IntoElement {{");
    if !root.node.visible {
        let _ = writeln!(out, "    // hidden: {}", sanitize_line_comment(&root.key));
        out.push_str("    gpui::Empty\n");
    } else {
        emit_gpui_node(&mut out, root, ctx, 1, None);
    }
    out.push('}');
    out
}

fn emit_gpui_node(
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
    let _ = writeln!(out, "{indent}div()");
    let prop = "    ".repeat(depth + 1);
    let _ = writeln!(out, "{prop}.id(\"{}\")", escape_string_literal(&rnode.key));
    if let Some((dx, dy)) = parent_offset {
        let _ = writeln!(out, "{prop}.absolute()");
        let _ = writeln!(out, "{prop}.left(px({}))", fmt_num(dx));
        let _ = writeln!(out, "{prop}.top(px({}))", fmt_num(dy));
    } else if node.kind != NodeKind::Text && has_positioned_child(rnode) {
        let _ = writeln!(out, "{prop}.relative()");
    }

    if let Some(al) = &node.auto_layout {
        match al.mode {
            LayoutMode::Horizontal => {
                let _ = writeln!(out, "{prop}.flex()");
                let _ = writeln!(out, "{prop}.flex_row()");
            }
            LayoutMode::Vertical => {
                let _ = writeln!(out, "{prop}.flex()");
                let _ = writeln!(out, "{prop}.flex_col()");
            }
            LayoutMode::Grid => {
                let _ = writeln!(out, "{prop}.grid()");
            }
            LayoutMode::None => {}
        }
        if al.wrap {
            let _ = writeln!(out, "{prop}.flex_wrap()");
        }
        match al.justify {
            Justify::Start => {}
            Justify::Center => {
                let _ = writeln!(out, "{prop}.justify_center()");
            }
            Justify::End => {
                let _ = writeln!(out, "{prop}.justify_end()");
            }
            Justify::SpaceBetween => {
                let _ = writeln!(out, "{prop}.justify_between()");
            }
            Justify::SpaceAround => {
                let _ = writeln!(out, "{prop}.justify_around()");
            }
            Justify::SpaceEvenly => {
                let _ = writeln!(out, "{prop}.justify_evenly()");
            }
        }
        match al.align_items {
            Align::Start | Align::SpaceBetween => {}
            Align::Center => {
                let _ = writeln!(out, "{prop}.items_center()");
            }
            Align::End => {
                let _ = writeln!(out, "{prop}.items_end()");
            }
            Align::Stretch => {
                let _ = writeln!(out, "{prop}.items_stretch()");
            }
            Align::Baseline => {
                let _ = writeln!(out, "{prop}.items_baseline()");
            }
        }
        if let Some((key, tok)) = resolve_gap_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            let _ = writeln!(out, "{prop}.gap({expr})");
        } else if al.gap > 0.0 {
            let _ = writeln!(out, "{prop}.gap(px({}))", fmt_num(al.gap));
        }
        if let Some((key, tok)) = resolve_padding_token(node) {
            let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
            let _ = writeln!(out, "{prop}.p({expr})");
        } else if has_any_padding(al.padding) {
            let p = al.padding;
            if is_uniform_padding(p) {
                let _ = writeln!(out, "{prop}.p(px({}))", fmt_num(p.top));
            } else if is_axis_padding(p) {
                let _ = writeln!(out, "{prop}.px(px({}))", fmt_num(p.left));
                let _ = writeln!(out, "{prop}.py(px({}))", fmt_num(p.top));
            } else {
                if p.top > 0.0 {
                    let _ = writeln!(out, "{prop}.pt(px({}))", fmt_num(p.top));
                }
                if p.right > 0.0 {
                    let _ = writeln!(out, "{prop}.pr(px({}))", fmt_num(p.right));
                }
                if p.bottom > 0.0 {
                    let _ = writeln!(out, "{prop}.pb(px({}))", fmt_num(p.bottom));
                }
                if p.left > 0.0 {
                    let _ = writeln!(out, "{prop}.pl(px({}))", fmt_num(p.left));
                }
            }
        }
    }

    if let Some((key, tok)) = resolve_width_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        let _ = writeln!(out, "{prop}.w({expr})");
    } else if node.layout_sizing_h == SizingMode::Fill {
        let _ = writeln!(out, "{prop}.w_full()");
    } else if node.width > 0.0 {
        let _ = writeln!(out, "{prop}.w(px({}))", fmt_num(node.width));
    }

    if let Some((key, tok)) = resolve_height_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        let _ = writeln!(out, "{prop}.h({expr})");
    } else if node.layout_sizing_v == SizingMode::Fill {
        let _ = writeln!(out, "{prop}.h_full()");
    } else if node.height > 0.0 {
        let _ = writeln!(out, "{prop}.h(px({}))", fmt_num(node.height));
    }

    if node.clips_content {
        let _ = writeln!(out, "{prop}.overflow_hidden()");
    }
    if node.opacity < 1.0 {
        let _ = writeln!(out, "{prop}.opacity({})", fmt_num(node.opacity));
    }

    if node.kind == NodeKind::Text {
        if let Some(spec) = resolve_text_color(&occ_id, node, ctx.doc, ctx.resolved) {
            let expr = format_color_spec(ctx, &occ_id, &spec);
            let _ = writeln!(out, "{prop}.text_color({expr})");
        }
        if let Some(text) = &node.text {
            if let Some((key, tok)) = resolve_font_size_token(node) {
                let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
                let _ = writeln!(out, "{prop}.text_size({expr})");
            } else {
                let _ = writeln!(
                    out,
                    "{prop}.text_size(px({}))",
                    fmt_num(text.default_style.font_size)
                );
            }
            if text.default_style.font.weight >= 600 {
                let _ = writeln!(out, "{prop}.font_weight(FontWeight::BOLD)");
            }
            let _ = writeln!(
                out,
                "{prop}.child(\"{}\")",
                escape_string_literal(&text.content)
            );
        }
        return;
    }

    if let Some(spec) = resolve_fill_color(&occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, &occ_id, &spec);
        let _ = writeln!(out, "{prop}.bg({expr})");
    }

    if let Some((weight, spec)) = resolve_stroke(&occ_id, node, ctx.doc, ctx.resolved) {
        let expr = format_color_spec(ctx, &occ_id, &spec);
        if (weight - 1.0).abs() < 1e-4 {
            let _ = writeln!(out, "{prop}.border_1()");
        } else if weight > 0.0 {
            let _ = writeln!(out, "{prop}.border(px({}))", fmt_num(weight));
        }
        let _ = writeln!(out, "{prop}.border_color({expr})");
    }

    if let Some((key, tok)) = resolve_radius_token(node) {
        let expr = ctx.format_dim_token_and_record(&occ_id, key, tok);
        let _ = writeln!(out, "{prop}.rounded({expr})");
    } else if has_any_radius(node.corner_radii) {
        let r = node.corner_radii;
        if is_uniform_radii(r) {
            let _ = writeln!(out, "{prop}.rounded(px({}))", fmt_num(r.top_left));
        } else {
            if r.top_left > 0.0 {
                let _ = writeln!(out, "{prop}.rounded_tl(px({}))", fmt_num(r.top_left));
            }
            if r.top_right > 0.0 {
                let _ = writeln!(out, "{prop}.rounded_tr(px({}))", fmt_num(r.top_right));
            }
            if r.bottom_right > 0.0 {
                let _ = writeln!(out, "{prop}.rounded_br(px({}))", fmt_num(r.bottom_right));
            }
            if r.bottom_left > 0.0 {
                let _ = writeln!(out, "{prop}.rounded_bl(px({}))", fmt_num(r.bottom_left));
            }
        }
    }

    for child in &rnode.children {
        if !child.node.visible {
            let _ = writeln!(
                out,
                "{prop}// hidden: {}",
                sanitize_line_comment(&child.key)
            );
            continue;
        }
        let offset = child_relative_offset(rnode, child);
        let _ = writeln!(out, "{prop}.child(");
        emit_gpui_node(out, child, ctx, depth + 2, offset);
        let _ = writeln!(out, "{prop})");
    }
}
