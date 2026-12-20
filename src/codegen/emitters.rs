use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::codegen::code_connect::{collect_subtree_code_connect, format_code_connect_label};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, Align, CodeConnectEntry, ColorRgba, CornerRadii, Justify, LayoutBox,
    LayoutMode, McpToolResult, NodeId, NodeKind, NodeRecord, OccurrenceId, Padding, PaintKind,
    ResolvedView, SizingMode, TextAlign, VariableValue, normalize_f32,
};
use crate::variables::export::tailwind_css_var_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TargetFramework {
    #[default]
    Gpui,
    ReactTailwind,
    SwiftUi,
    KotlinCompose,
}

impl TargetFramework {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpui => "gpui",
            Self::ReactTailwind => "react-tailwind",
            Self::SwiftUi => "swiftui",
            Self::KotlinCompose => "kotlin-compose",
        }
    }

    pub fn language(self) -> &'static str {
        match self {
            Self::Gpui => "rust",
            Self::ReactTailwind => "tsx",
            Self::SwiftUi => "swift",
            Self::KotlinCompose => "kotlin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignContextOutput {
    pub node_id: String,
    pub framework: TargetFramework,
    pub language: String,
    pub code: String,
    pub layout_boxes: BTreeMap<String, LayoutBox>,
    pub resolved_tokens: BTreeMap<String, serde_json::Value>,
    pub code_connect_hints: BTreeMap<String, CodeConnectEntry>,
    pub diagnostics: Vec<String>,
}

pub fn select_framework(
    client_frameworks: Option<&str>,
    client_languages: Option<&str>,
) -> TargetFramework {
    if let Some(frameworks) = client_frameworks {
        for raw in frameworks.split(',') {
            let normalized = raw.trim().to_ascii_lowercase().replace(' ', "-");
            match normalized.as_str() {
                "gpui" => return TargetFramework::Gpui,
                "react" | "react-tailwind" | "react_tailwind" | "reacttailwind" | "tailwind"
                | "tailwindcss" | "tsx" | "jsx" | "next" | "nextjs" => {
                    return TargetFramework::ReactTailwind;
                }
                "swiftui" | "swift-ui" | "swift_ui" => return TargetFramework::SwiftUi,
                "kotlin-compose" | "kotlin_compose" | "kotlincompose" | "compose"
                | "jetpack-compose" | "jetpack_compose" => {
                    return TargetFramework::KotlinCompose;
                }
                _ => {}
            }
        }
    }

    if let Some(languages) = client_languages {
        for raw in languages.split(',') {
            let normalized = raw.trim().to_ascii_lowercase();
            match normalized.as_str() {
                "rust" | "rs" => return TargetFramework::Gpui,
                "typescript" | "ts" | "tsx" | "javascript" | "js" | "jsx" => {
                    return TargetFramework::ReactTailwind;
                }
                "swift" => return TargetFramework::SwiftUi,
                "kotlin" | "kt" => return TargetFramework::KotlinCompose,
                _ => {}
            }
        }
    }

    TargetFramework::Gpui
}

struct RenderNode {
    key: String,
    source_node_id: String,
    component_id: Option<String>,
    node: NodeRecord,
    layout: LayoutBox,
    children: Vec<RenderNode>,
}

struct EmitCtx<'a> {
    framework: TargetFramework,
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    code_connect_hints: &'a BTreeMap<String, CodeConnectEntry>,
    referenced_tokens: BTreeSet<String>,
    diagnostics: Vec<String>,
}

impl<'a> EmitCtx<'a> {
    fn record_token(&mut self, token: &str) {
        self.referenced_tokens.insert(token.to_owned());
    }

    fn format_token_and_record(&mut self, token: &str) -> String {
        self.record_token(token);
        if self.framework == TargetFramework::ReactTailwind {
            let var_name = tailwind_css_var_name(self.doc, &self.resolved.tokens, token);
            format!("var({var_name})")
        } else {
            format_token_ref(self.framework, token)
        }
    }

    fn node_code_connect(&self, rnode: &RenderNode) -> Option<&'a CodeConnectEntry> {
        self.code_connect_hints
            .get(&rnode.key)
            .or_else(|| self.code_connect_hints.get(&rnode.source_node_id))
            .or_else(|| {
                rnode
                    .component_id
                    .as_deref()
                    .and_then(|cid| self.code_connect_hints.get(cid))
            })
    }

    fn finalize_tokens(&mut self) -> BTreeMap<String, serde_json::Value> {
        let mut out = BTreeMap::new();
        for token in &self.referenced_tokens {
            let trimmed = token.trim();
            let stripped = trimmed
                .strip_prefix('$')
                .or_else(|| trimmed.strip_prefix('@'))
                .unwrap_or(trimmed)
                .trim();
            let normalized = if let Some((col, rest)) = stripped.split_once('/')
                && !col.contains('.')
            {
                format!("{col}.{rest}")
            } else {
                stripped.to_owned()
            };
            let with_dollar = format!("${normalized}");
            let found = self
                .resolved
                .tokens
                .values
                .get(token)
                .or_else(|| self.resolved.tokens.values.get(stripped))
                .or_else(|| self.resolved.tokens.values.get(&normalized))
                .or_else(|| self.resolved.tokens.values.get(&with_dollar));
            if let Some(val) = found {
                out.insert(token.clone(), variable_value_to_json(val));
            } else {
                out.insert(token.clone(), serde_json::Value::Null);
                self.diagnostics
                    .push(format!("unresolved token reference: {token}"));
            }
        }
        out
    }
}

fn variable_value_to_json(val: &VariableValue) -> serde_json::Value {
    match val {
        VariableValue::Color(color) => serde_json::Value::String(color.to_hex_string()),
        VariableValue::Float(num) => serde_json::json!(normalize_f32(*num)),
        VariableValue::String(text) => serde_json::Value::String(text.clone()),
        VariableValue::Boolean(flag) => serde_json::Value::Bool(*flag),
        VariableValue::Alias { collection, name } => {
            serde_json::json!({ "alias": format!("{collection}/{name}") })
        }
    }
}

fn layout_from_node(node: &NodeRecord) -> LayoutBox {
    let x = normalize_f32(node.transform.m02);
    let y = normalize_f32(node.transform.m12);
    let width = normalize_f32(node.width);
    let height = normalize_f32(node.height);
    LayoutBox {
        x,
        y,
        width,
        height,
        render_x: x,
        render_y: y,
        render_width: width,
        render_height: height,
    }
}

fn build_from_resolved(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    visited: &mut BTreeSet<OccurrenceId>,
    layout_boxes: &mut BTreeMap<String, LayoutBox>,
    diagnostics: &mut Vec<String>,
) -> Option<RenderNode> {
    if !visited.insert(occ_id.clone()) {
        diagnostics.push(format!("cycle detected at occurrence `{occ_id}`"));
        return None;
    }
    let inst = resolved.instances.get(occ_id)?;
    let layout = resolved
        .layout
        .get(occ_id)
        .copied()
        .unwrap_or_else(|| layout_from_node(&inst.effective_node));
    let key = inst.occurrence_id.as_str().to_owned();
    layout_boxes.insert(key.clone(), layout);

    let mut children = Vec::with_capacity(inst.children.len());
    for child_id in &inst.children {
        if let Some(child) =
            build_from_resolved(resolved, child_id, visited, layout_boxes, diagnostics)
        {
            children.push(child);
        }
    }
    visited.remove(occ_id);

    Some(RenderNode {
        key,
        source_node_id: inst.source_node_id.as_str().to_owned(),
        component_id: inst.component_id.as_ref().map(|id| id.as_str().to_owned()),
        node: inst.effective_node.clone(),
        layout,
        children,
    })
}

fn build_from_doc(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &NodeId,
    visited: &mut BTreeSet<NodeId>,
    layout_boxes: &mut BTreeMap<String, LayoutBox>,
    diagnostics: &mut Vec<String>,
) -> Option<RenderNode> {
    if !visited.insert(node_id.clone()) {
        diagnostics.push(format!("cycle detected at node `{node_id}`"));
        return None;
    }
    let node = doc.nodes.get(node_id)?;
    let occ_key = OccurrenceId::new(node_id.as_str());
    let layout = resolved
        .layout
        .get(&occ_key)
        .copied()
        .unwrap_or_else(|| layout_from_node(node));
    let key = node_id.as_str().to_owned();
    layout_boxes.insert(key.clone(), layout);

    let mut children = Vec::with_capacity(node.children.len());
    for child_id in &node.children {
        if let Some(child) =
            build_from_doc(doc, resolved, child_id, visited, layout_boxes, diagnostics)
        {
            children.push(child);
        }
    }
    visited.remove(node_id);

    Some(RenderNode {
        key: key.clone(),
        source_node_id: key,
        component_id: node.component_id.as_ref().map(|id| id.as_str().to_owned()),
        node: node.clone(),
        layout,
        children,
    })
}

struct ResolvedTarget {
    root: RenderNode,
    root_occ: OccurrenceId,
    layout_boxes: BTreeMap<String, LayoutBox>,
    diagnostics: Vec<String>,
}

fn resolve_target_tree(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
) -> DesignResult<ResolvedTarget> {
    let mut layout_boxes = BTreeMap::new();
    let mut diagnostics = Vec::new();

    let exact_occ = OccurrenceId::new(node_id);
    if resolved.instances.contains_key(&exact_occ) {
        let mut visited = BTreeSet::new();
        let root = build_from_resolved(
            resolved,
            &exact_occ,
            &mut visited,
            &mut layout_boxes,
            &mut diagnostics,
        )
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}`")))?;
        return Ok(ResolvedTarget {
            root,
            root_occ: exact_occ,
            layout_boxes,
            diagnostics,
        });
    }

    let matching_occs: Vec<OccurrenceId> = resolved
        .instances
        .values()
        .filter(|inst| inst.source_node_id.as_str() == node_id)
        .map(|inst| inst.occurrence_id.clone())
        .collect();
    if let Some(first_occ) = matching_occs.first() {
        if matching_occs.len() > 1 {
            diagnostics.push(format!(
                "multiple instances matched `{node_id}`; selected `{first_occ}`"
            ));
        }
        let mut visited = BTreeSet::new();
        let root = build_from_resolved(
            resolved,
            first_occ,
            &mut visited,
            &mut layout_boxes,
            &mut diagnostics,
        )
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}`")))?;
        return Ok(ResolvedTarget {
            root,
            root_occ: first_occ.clone(),
            layout_boxes,
            diagnostics,
        });
    }

    let doc_node_id = NodeId::new(node_id);
    let resolved_doc_id = if doc.nodes.contains_key(&doc_node_id) {
        Some(doc_node_id)
    } else {
        doc.nodes
            .iter()
            .find(|(_, n)| n.source_id.as_ref().is_some_and(|s| s.as_str() == node_id))
            .map(|(id, _)| id.clone())
    };
    if let Some(found_id) = resolved_doc_id {
        let occ = OccurrenceId::new(found_id.as_str());
        let mut visited = BTreeSet::new();
        let root = build_from_doc(
            doc,
            resolved,
            &found_id,
            &mut visited,
            &mut layout_boxes,
            &mut diagnostics,
        )
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}`")))?;
        return Ok(ResolvedTarget {
            root,
            root_occ: occ,
            layout_boxes,
            diagnostics,
        });
    }

    Err(DesignError::NotFound(format!("node `{node_id}`")))
}

fn token_parts(token: &str) -> Vec<String> {
    let stripped = token.strip_prefix('$').unwrap_or(token);
    stripped
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn format_token_ref(framework: TargetFramework, token: &str) -> String {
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

fn to_pascal_ident(raw: &str, fallback: &str) -> String {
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
    out
}

fn fmt_num(value: f32) -> String {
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

fn escape_string_literal(raw: &str) -> String {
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

fn find_binding<'a>(node: &'a NodeRecord, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(val) = node.variable_bindings.fields.get(*key) {
            return Some(val.as_str());
        }
    }
    None
}

enum ColorSpec {
    Token(String),
    Hex(ColorRgba),
}

fn resolve_fill_color(node: &NodeRecord) -> Option<ColorSpec> {
    if let Some((vis_idx, first_visible)) = node.fills.iter().enumerate().find(|(_, f)| f.visible) {
        let idx_keys = [
            format!("fills[{vis_idx}].color"),
            format!("fills.{vis_idx}.color"),
            format!("fills[{vis_idx}]"),
            format!("fills.{vis_idx}"),
        ];
        for key in &idx_keys {
            if let Some(tok) = node.variable_bindings.fields.get(key) {
                return Some(ColorSpec::Token(tok.clone()));
            }
        }
        if let PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } = &first_visible.kind
        {
            return Some(ColorSpec::Token(tok.clone()));
        }
        if let Some(tok) = find_binding(node, &["fill", "fills", "background", "bg"]) {
            return Some(ColorSpec::Token(tok.to_owned()));
        }
        if let PaintKind::Solid { color, .. } = &first_visible.kind {
            return Some(ColorSpec::Hex(*color));
        }
        return None;
    }
    if node.fills.is_empty()
        && let Some(tok) = find_binding(node, &["fill", "fills", "background", "bg"])
    {
        return Some(ColorSpec::Token(tok.to_owned()));
    }
    None
}

fn resolve_text_color(node: &NodeRecord) -> Option<ColorSpec> {
    if let Some(text) = &node.text
        && let Some(tok) = &text.default_style.color_token
    {
        return Some(ColorSpec::Token(tok.clone()));
    }
    if let Some(tok) = find_binding(
        node,
        &[
            "text.color",
            "text.default_style.color",
            "text_color",
            "textColor",
            "color",
        ],
    ) {
        return Some(ColorSpec::Token(tok.to_owned()));
    }
    if let Some(text) = &node.text
        && let Some(color) = text.default_style.color
    {
        return Some(ColorSpec::Hex(color));
    }
    resolve_fill_color(node)
}

fn resolve_font_size_token(node: &NodeRecord) -> Option<&str> {
    find_binding(
        node,
        &[
            "font_size",
            "fontSize",
            "text.font_size",
            "text.default_style.font_size",
            "text_size",
            "textSize",
        ],
    )
}

fn resolve_stroke(node: &NodeRecord) -> Option<(f32, ColorSpec)> {
    let (vis_idx, first_visible) = node
        .strokes
        .iter()
        .enumerate()
        .find(|(_, s)| s.paint.visible)?;
    let weight = normalize_f32(first_visible.weight);
    let idx_keys = [
        format!("strokes[{vis_idx}].color"),
        format!("strokes.{vis_idx}.color"),
        format!("strokes[{vis_idx}].paint.color"),
        format!("strokes.{vis_idx}.paint.color"),
        format!("strokes[{vis_idx}]"),
        format!("strokes.{vis_idx}"),
    ];
    for key in &idx_keys {
        if let Some(tok) = node.variable_bindings.fields.get(key) {
            return Some((weight, ColorSpec::Token(tok.clone())));
        }
    }
    if let PaintKind::Solid {
        token_ref: Some(tok),
        ..
    } = &first_visible.paint.kind
    {
        return Some((weight, ColorSpec::Token(tok.clone())));
    }
    if let Some(tok) = find_binding(node, &["stroke", "strokes", "border_color", "borderColor"]) {
        return Some((weight, ColorSpec::Token(tok.to_owned())));
    }
    if let PaintKind::Solid { color, .. } = &first_visible.paint.kind {
        return Some((weight, ColorSpec::Hex(*color)));
    }
    None
}

fn resolve_radius_token(node: &NodeRecord) -> Option<&str> {
    find_binding(
        node,
        &["corner_radius", "cornerRadius", "radius", "rounded"],
    )
}

fn resolve_gap_token(node: &NodeRecord) -> Option<&str> {
    find_binding(node, &["gap", "spacing", "item_spacing", "itemSpacing"])
}

fn resolve_padding_token(node: &NodeRecord) -> Option<&str> {
    find_binding(node, &["padding"])
}

fn resolve_width_token(node: &NodeRecord) -> Option<&str> {
    find_binding(node, &["width"])
}

fn resolve_height_token(node: &NodeRecord) -> Option<&str> {
    find_binding(node, &["height"])
}

fn is_uniform_radii(radii: CornerRadii) -> bool {
    (radii.top_left - radii.top_right).abs() < 1e-4
        && (radii.top_left - radii.bottom_right).abs() < 1e-4
        && (radii.top_left - radii.bottom_left).abs() < 1e-4
}

fn has_any_radius(radii: CornerRadii) -> bool {
    radii.top_left > 0.0
        || radii.top_right > 0.0
        || radii.bottom_right > 0.0
        || radii.bottom_left > 0.0
}

fn is_uniform_padding(p: Padding) -> bool {
    (p.top - p.right).abs() < 1e-4
        && (p.top - p.bottom).abs() < 1e-4
        && (p.top - p.left).abs() < 1e-4
}

fn is_axis_padding(p: Padding) -> bool {
    (p.top - p.bottom).abs() < 1e-4 && (p.left - p.right).abs() < 1e-4
}

fn has_any_padding(p: Padding) -> bool {
    p.top > 0.0 || p.right > 0.0 || p.bottom > 0.0 || p.left > 0.0
}

fn format_color_spec(ctx: &mut EmitCtx<'_>, spec: &ColorSpec) -> String {
    match spec {
        ColorSpec::Token(tok) => ctx.format_token_and_record(tok),
        ColorSpec::Hex(color) => format_unbound_color(ctx.framework, *color),
    }
}

fn format_unbound_color(framework: TargetFramework, c: ColorRgba) -> String {
    let to_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    let r = to_u8(c.r);
    let g = to_u8(c.g);
    let b = to_u8(c.b);
    let a = to_u8(c.a);
    match framework {
        TargetFramework::Gpui => {
            if a == u8::MAX {
                format!("rgb(0x{r:02x}{g:02x}{b:02x})")
            } else {
                format!("rgba(0x{r:02x}{g:02x}{b:02x}{a:02x})")
            }
        }
        TargetFramework::ReactTailwind => c.to_hex_string(),
        TargetFramework::SwiftUi => format!("Color(hex: \"{}\")", c.to_hex_string()),
        TargetFramework::KotlinCompose => format!("Color(0x{a:02x}{r:02x}{g:02x}{b:02x})"),
    }
}

fn format_layout_summary(layout: &LayoutBox) -> String {
    format!(
        "x={}, y={}, w={}, h={}",
        fmt_num(layout.x),
        fmt_num(layout.y),
        fmt_num(layout.width),
        fmt_num(layout.height)
    )
}

fn write_header_comments(
    out: &mut String,
    root: &RenderNode,
    code_connect_hints: &BTreeMap<String, CodeConnectEntry>,
) {
    let _ = writeln!(
        out,
        "// node: {} | layout: {}",
        root.key,
        format_layout_summary(&root.layout)
    );
    for (id, entry) in code_connect_hints {
        let _ = writeln!(
            out,
            "// code-connect: {id} -> {} ({}) [{}]",
            entry.component_name,
            entry.source,
            format_code_connect_label(&entry.label)
        );
    }
}

fn emit_gpui(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let fn_name = to_snake_ident(&root.node.name, &root.source_node_id);
    let _ = writeln!(out, "pub fn {fn_name}() -> impl IntoElement {{");
    emit_gpui_node(&mut out, root, ctx, 1);
    out.push('}');
    out
}

fn emit_gpui_node(out: &mut String, rnode: &RenderNode, ctx: &mut EmitCtx<'_>, depth: usize) {
    let indent = "    ".repeat(depth);
    let node = &rnode.node;
    if !node.visible {
        let _ = writeln!(out, "{indent}// hidden: {}", rnode.key);
        return;
    }
    if let Some(entry) = ctx.node_code_connect(rnode) {
        let _ = writeln!(
            out,
            "{indent}// code-connect: {} ({})",
            entry.component_name, entry.source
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
        if let Some(tok) = resolve_gap_token(node) {
            let expr = ctx.format_token_and_record(tok);
            let _ = writeln!(out, "{prop}.gap({expr})");
        } else if al.gap > 0.0 {
            let _ = writeln!(out, "{prop}.gap(px({}))", fmt_num(al.gap));
        }
        if let Some(tok) = resolve_padding_token(node) {
            let expr = ctx.format_token_and_record(tok);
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

    if let Some(tok) = resolve_width_token(node) {
        let expr = ctx.format_token_and_record(tok);
        let _ = writeln!(out, "{prop}.w({expr})");
    } else if node.layout_sizing_h == SizingMode::Fill {
        let _ = writeln!(out, "{prop}.w_full()");
    } else if node.width > 0.0 {
        let _ = writeln!(out, "{prop}.w(px({}))", fmt_num(node.width));
    }

    if let Some(tok) = resolve_height_token(node) {
        let expr = ctx.format_token_and_record(tok);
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
        if let Some(spec) = resolve_text_color(node) {
            let expr = format_color_spec(ctx, &spec);
            let _ = writeln!(out, "{prop}.text_color({expr})");
        }
        if let Some(text) = &node.text {
            if let Some(tok) = resolve_font_size_token(node) {
                let expr = ctx.format_token_and_record(tok);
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

    if let Some(spec) = resolve_fill_color(node) {
        let expr = format_color_spec(ctx, &spec);
        let _ = writeln!(out, "{prop}.bg({expr})");
    }

    if let Some((weight, spec)) = resolve_stroke(node) {
        let expr = format_color_spec(ctx, &spec);
        if (weight - 1.0).abs() < 1e-4 {
            let _ = writeln!(out, "{prop}.border_1()");
        } else if weight > 0.0 {
            let _ = writeln!(out, "{prop}.border(px({}))", fmt_num(weight));
        }
        let _ = writeln!(out, "{prop}.border_color({expr})");
    }

    if let Some(tok) = resolve_radius_token(node) {
        let expr = ctx.format_token_and_record(tok);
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
            let _ = writeln!(out, "{prop}// hidden: {}", child.key);
            continue;
        }
        let _ = writeln!(out, "{prop}.child(");
        emit_gpui_node(out, child, ctx, depth + 2);
        let _ = writeln!(out, "{prop})");
    }
}

fn emit_react_tailwind(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let component = to_pascal_ident(&root.node.name, &root.source_node_id);
    let _ = writeln!(out, "export function {component}() {{");
    let _ = writeln!(out, "  // layout: {}", format_layout_summary(&root.layout));
    if !root.node.visible {
        let _ = writeln!(out, "  // hidden: {}", root.key);
        out.push_str("  return null;\n");
        out.push('}');
        return out;
    }
    out.push_str("  return (\n");
    emit_react_node(&mut out, root, ctx, 2, true);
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
) {
    let indent = "  ".repeat(depth);
    let node = &rnode.node;
    if !node.visible {
        if !is_root {
            let _ = writeln!(out, "{indent}{{/* hidden: {} */}}", rnode.key);
        }
        return;
    }
    if !is_root {
        if let Some(entry) = ctx.node_code_connect(rnode) {
            let _ = writeln!(
                out,
                "{indent}{{/* code-connect: {} ({}) */}}",
                entry.component_name, entry.source
            );
        }
        let _ = writeln!(
            out,
            "{indent}{{/* layout: {} */}}",
            format_layout_summary(&rnode.layout)
        );
    }

    let mut classes = Vec::new();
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
        if let Some(tok) = resolve_gap_token(node) {
            let expr = ctx.format_token_and_record(tok);
            classes.push(format!("gap-[{expr}]"));
        } else if al.gap > 0.0 {
            classes.push(format!("gap-[{}px]", fmt_num(al.gap)));
        }
        if let Some(tok) = resolve_padding_token(node) {
            let expr = ctx.format_token_and_record(tok);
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

    if let Some(tok) = resolve_width_token(node) {
        let expr = ctx.format_token_and_record(tok);
        classes.push(format!("w-[{expr}]"));
    } else if node.layout_sizing_h == SizingMode::Fill {
        classes.push("w-full".to_owned());
    } else if node.width > 0.0 {
        classes.push(format!("w-[{}px]", fmt_num(node.width)));
    }

    if let Some(tok) = resolve_height_token(node) {
        let expr = ctx.format_token_and_record(tok);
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
        if let Some(spec) = resolve_text_color(node) {
            let expr = format_color_spec(ctx, &spec);
            classes.push(format!("text-[{expr}]"));
        }
        if let Some(text) = &node.text {
            if let Some(tok) = resolve_font_size_token(node) {
                let expr = ctx.format_token_and_record(tok);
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

    if let Some(spec) = resolve_fill_color(node) {
        let expr = format_color_spec(ctx, &spec);
        classes.push(format!("bg-[{expr}]"));
    }

    if let Some((weight, spec)) = resolve_stroke(node) {
        let expr = format_color_spec(ctx, &spec);
        if (weight - 1.0).abs() < 1e-4 {
            classes.push("border".to_owned());
        } else if weight > 0.0 {
            classes.push(format!("border-[{}px]", fmt_num(weight)));
        }
        classes.push(format!("border-[{expr}]"));
    }

    if let Some(tok) = resolve_radius_token(node) {
        let expr = ctx.format_token_and_record(tok);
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
            emit_react_node(out, child, ctx, depth + 1, false);
        }
        let _ = writeln!(out, "{indent}</div>");
    }
}

fn emit_swiftui(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let view_name = to_pascal_ident(&root.node.name, &root.source_node_id);
    let _ = writeln!(out, "struct {view_name}: View {{");
    out.push_str("    var body: some View {\n");
    emit_swiftui_node(&mut out, root, ctx, 2);
    out.push_str("    }\n");
    out.push('}');
    out
}

fn emit_swiftui_node(out: &mut String, rnode: &RenderNode, ctx: &mut EmitCtx<'_>, depth: usize) {
    let indent = "    ".repeat(depth);
    let node = &rnode.node;
    if !node.visible {
        let _ = writeln!(out, "{indent}// hidden: {}", rnode.key);
        return;
    }
    if let Some(entry) = ctx.node_code_connect(rnode) {
        let _ = writeln!(
            out,
            "{indent}// code-connect: {} ({})",
            entry.component_name, entry.source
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
            let size_expr = if let Some(tok) = resolve_font_size_token(node) {
                ctx.format_token_and_record(tok)
            } else {
                fmt_num(text.default_style.font_size)
            };
            let _ = writeln!(
                out,
                "{indent}    .font(.system(size: {size_expr}, weight: {weight}))"
            );
            if let Some(spec) = resolve_text_color(node) {
                let expr = format_color_spec(ctx, &spec);
                let _ = writeln!(out, "{indent}    .foregroundStyle({expr})");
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
        if let Some(tok) = resolve_radius_token(node) {
            let expr = ctx.format_token_and_record(tok);
            let _ = writeln!(out, "{indent}RoundedRectangle(cornerRadius: {expr})");
        } else {
            let _ = writeln!(
                out,
                "{indent}RoundedRectangle(cornerRadius: {})",
                fmt_num(node.corner_radii.top_left)
            );
        }
        if let Some(spec) = resolve_fill_color(node) {
            let expr = format_color_spec(ctx, &spec);
            let _ = writeln!(out, "{indent}    .fill({expr})");
        }
        emit_swiftui_size_and_effects(out, node, ctx, depth + 1, false);
        return;
    }

    let mut args = Vec::new();
    if let Some(al) = &node.auto_layout
        && matches!(al.mode, LayoutMode::Vertical | LayoutMode::Horizontal)
    {
        if let Some(tok) = resolve_gap_token(node) {
            let expr = ctx.format_token_and_record(tok);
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
        emit_swiftui_node(out, child, ctx, depth + 1);
    }
    let _ = writeln!(out, "{indent}}}");

    if let Some(al) = &node.auto_layout {
        if let Some(tok) = resolve_padding_token(node) {
            let expr = ctx.format_token_and_record(tok);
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
    emit_swiftui_size_and_effects(out, node, ctx, depth, true);
}

fn emit_swiftui_size_and_effects(
    out: &mut String,
    node: &NodeRecord,
    ctx: &mut EmitCtx<'_>,
    depth: usize,
    emit_background: bool,
) {
    let indent = "    ".repeat(depth);
    let mut frame_args = Vec::new();
    if let Some(tok) = resolve_width_token(node) {
        let expr = ctx.format_token_and_record(tok);
        frame_args.push(format!("width: {expr}"));
    } else if node.layout_sizing_h == SizingMode::Fill {
        frame_args.push("maxWidth: .infinity".to_owned());
    } else if node.width > 0.0 {
        frame_args.push(format!("width: {}", fmt_num(node.width)));
    }
    if let Some(tok) = resolve_height_token(node) {
        let expr = ctx.format_token_and_record(tok);
        frame_args.push(format!("height: {expr}"));
    } else if node.layout_sizing_v == SizingMode::Fill {
        frame_args.push("maxHeight: .infinity".to_owned());
    } else if node.height > 0.0 {
        frame_args.push(format!("height: {}", fmt_num(node.height)));
    }
    if !frame_args.is_empty() {
        let _ = writeln!(out, "{indent}.frame({})", frame_args.join(", "));
    }
    if emit_background && let Some(spec) = resolve_fill_color(node) {
        let expr = format_color_spec(ctx, &spec);
        let _ = writeln!(out, "{indent}.background({expr})");
    }
    if emit_background {
        if let Some(tok) = resolve_radius_token(node) {
            let expr = ctx.format_token_and_record(tok);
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
    if let Some((weight, spec)) = resolve_stroke(node) {
        let expr = format_color_spec(ctx, &spec);
        let radius_expr = if let Some(tok) = resolve_radius_token(node) {
            ctx.format_token_and_record(tok)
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
}

fn emit_kotlin_compose(root: &RenderNode, ctx: &mut EmitCtx<'_>) -> String {
    let mut out = String::new();
    write_header_comments(&mut out, root, ctx.code_connect_hints);
    let fn_name = to_pascal_ident(&root.node.name, &root.source_node_id);
    out.push_str("@Composable\n");
    let _ = writeln!(out, "fun {fn_name}() {{");
    emit_compose_node(&mut out, root, ctx, 1);
    out.push('}');
    out
}

fn emit_compose_node(out: &mut String, rnode: &RenderNode, ctx: &mut EmitCtx<'_>, depth: usize) {
    let indent = "    ".repeat(depth);
    let node = &rnode.node;
    if !node.visible {
        let _ = writeln!(out, "{indent}// hidden: {}", rnode.key);
        return;
    }
    if let Some(entry) = ctx.node_code_connect(rnode) {
        let _ = writeln!(
            out,
            "{indent}// code-connect: {} ({})",
            entry.component_name, entry.source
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
            if let Some(spec) = resolve_text_color(node) {
                let expr = format_color_spec(ctx, &spec);
                args.push(format!("color = {expr}"));
            }
            if let Some(tok) = resolve_font_size_token(node) {
                let expr = ctx.format_token_and_record(tok);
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
    if let Some(tok) = resolve_width_token(node) {
        let expr = ctx.format_token_and_record(tok);
        modifiers.push(format!(".width({expr})"));
    } else if node.layout_sizing_h == SizingMode::Fill {
        modifiers.push(".fillMaxWidth()".to_owned());
    } else if node.width > 0.0 {
        modifiers.push(format!(".width({}.dp)", fmt_num(node.width)));
    }
    if let Some(tok) = resolve_height_token(node) {
        let expr = ctx.format_token_and_record(tok);
        modifiers.push(format!(".height({expr})"));
    } else if node.layout_sizing_v == SizingMode::Fill {
        modifiers.push(".fillMaxHeight()".to_owned());
    } else if node.height > 0.0 {
        modifiers.push(format!(".height({}.dp)", fmt_num(node.height)));
    }

    let shape_expr = if let Some(tok) = resolve_radius_token(node) {
        let expr = ctx.format_token_and_record(tok);
        Some(format!("RoundedCornerShape({expr})"))
    } else if has_any_radius(node.corner_radii) {
        Some(format!(
            "RoundedCornerShape({}.dp)",
            fmt_num(node.corner_radii.top_left)
        ))
    } else {
        None
    };

    if let Some(spec) = resolve_fill_color(node) {
        let expr = format_color_spec(ctx, &spec);
        if let Some(shape) = &shape_expr {
            modifiers.push(format!(".background({expr}, {shape})"));
        } else {
            modifiers.push(format!(".background({expr})"));
        }
    }
    if let Some((weight, spec)) = resolve_stroke(node) {
        let expr = format_color_spec(ctx, &spec);
        if let Some(shape) = &shape_expr {
            modifiers.push(format!(".border({}.dp, {expr}, {shape})", fmt_num(weight)));
        } else {
            modifiers.push(format!(".border({}.dp, {expr})", fmt_num(weight)));
        }
    }
    if let Some(al) = &node.auto_layout {
        if let Some(tok) = resolve_padding_token(node) {
            let expr = ctx.format_token_and_record(tok);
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
                if let Some(tok) = resolve_gap_token(node) {
                    let expr = ctx.format_token_and_record(tok);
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
                if let Some(tok) = resolve_gap_token(node) {
                    let expr = ctx.format_token_and_record(tok);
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
            emit_compose_node(out, child, ctx, depth + 1);
        }
        let _ = writeln!(out, "{indent}}}");
    }
}

pub fn get_design_context(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
    client_frameworks: Option<&str>,
    client_languages: Option<&str>,
) -> DesignResult<DesignContextOutput> {
    let framework = select_framework(client_frameworks, client_languages);
    let target = resolve_target_tree(doc, resolved, node_id)?;
    let code_connect_hints = collect_subtree_code_connect(doc, resolved, &target.root_occ)?;

    let mut ctx = EmitCtx {
        framework,
        doc,
        resolved,
        code_connect_hints: &code_connect_hints,
        referenced_tokens: BTreeSet::new(),
        diagnostics: target.diagnostics,
    };

    let code = match framework {
        TargetFramework::Gpui => emit_gpui(&target.root, &mut ctx),
        TargetFramework::ReactTailwind => emit_react_tailwind(&target.root, &mut ctx),
        TargetFramework::SwiftUi => emit_swiftui(&target.root, &mut ctx),
        TargetFramework::KotlinCompose => emit_kotlin_compose(&target.root, &mut ctx),
    };

    let resolved_tokens = ctx.finalize_tokens();
    let diagnostics = ctx.diagnostics;

    Ok(DesignContextOutput {
        node_id: target.root.key,
        framework,
        language: framework.language().to_owned(),
        code,
        layout_boxes: target.layout_boxes,
        resolved_tokens,
        code_connect_hints,
        diagnostics,
    })
}

pub fn get_design_context_mcp(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
    client_frameworks: Option<&str>,
    client_languages: Option<&str>,
) -> DesignResult<McpToolResult> {
    let output = get_design_context(doc, resolved, node_id, client_frameworks, client_languages)?;
    let mut text = String::new();
    let _ = writeln!(
        text,
        "Design context for `{}` ({}, {}):",
        output.node_id,
        output.framework.as_str(),
        output.language
    );
    let _ = writeln!(text, "```{}", output.language);
    let _ = writeln!(text, "{}", output.code);
    text.push_str("```");
    if !output.code_connect_hints.is_empty() {
        let _ = write!(
            text,
            "\nCode Connect hints: {}",
            output.code_connect_hints.len()
        );
    }
    if !output.diagnostics.is_empty() {
        let _ = write!(text, "\nDiagnostics: {}", output.diagnostics.join("; "));
    }
    let structured =
        serde_json::to_value(&output).map_err(|err| DesignError::Internal(err.to_string()))?;
    Ok(McpToolResult::ok(text, structured))
}
