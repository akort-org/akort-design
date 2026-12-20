use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, Align, AutoLayout, BlendMode, BooleanOp, CodeConnectEntry, CodeConnectLabel,
    ColorRgba, ComponentPropDef, ComponentPropType, ConstraintAxis, CornerRadii,
    DocumentColorProfile, Effect, EffectKind, FontSpec, GradientStop, GridTrack, ImageScaleMode,
    InstanceOverride, Justify, LayoutMode, LetterSpacing, LineHeight, ListStyle, MaskKind,
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind,
    ParsedModule, SharedStyle, SharedStyleKind, SizingMode, SlotDecl, SlotFill, SourceId,
    SourceSpan, Stroke, StrokeAlign, StrokeCap, StrokeJoin, TextAlign, TextAlignVertical,
    TextAutoResize, TextCase, TextData, TextDecoration, TextStyle, Transform2D, UseDecl,
    VariableCollection, VariableType, VariableValue, is_valid_source_id, normalize_f32,
};
use crate::traits::DesignFormatter;

pub(crate) const MISSING_ID_PREFIX: &str = "__missing_";
pub(crate) const IMPLICIT_PAGE_ID: &str = "page.default";
pub(crate) const IMPLICIT_PAGE_NAME: &str = "Page 1";

#[derive(Debug, Default, Clone, Copy)]
pub struct AkDesignFormatter;

impl AkDesignFormatter {
    pub fn new() -> Self {
        Self
    }
}

impl DesignFormatter for AkDesignFormatter {
    fn format(&self, doc: &AkDesignDocument) -> String {
        let empty_slots = BTreeMap::new();
        let empty_fills = BTreeMap::new();
        let empty_spans = BTreeMap::new();
        format_inner(
            doc,
            None,
            &[],
            &empty_slots,
            &empty_fills,
            &empty_spans,
            ModuleKind::SingleFile,
        )
    }

    fn format_module(&self, module: &ParsedModule) -> DesignResult<String> {
        Ok(format_inner(
            &module.document,
            module.preservation_ref.as_deref(),
            &module.uses,
            &module.slots,
            &module.slot_fills,
            &module.spans,
            module.kind,
        ))
    }

    fn assign_missing_ids(&self, doc: &mut AkDesignDocument) {
        let _ = assign_missing_ids_with_map(doc);
    }
}

pub(crate) fn assign_missing_ids_with_map(doc: &mut AkDesignDocument) -> BTreeMap<NodeId, NodeId> {
    let target_pages: BTreeSet<NodeId> = doc
        .pages
        .iter()
        .filter(|page| is_missing_id(page.id.as_str(), true))
        .map(|page| page.id.clone())
        .collect();
    let target_nodes: BTreeSet<NodeId> = doc
        .nodes
        .iter()
        .filter(|(key, node)| needs_node_id(key, node))
        .map(|(key, _)| key.clone())
        .collect();
    assign_missing_ids_for_targets(doc, &target_nodes, &target_pages)
}

pub(crate) fn assign_missing_ids_for_targets(
    doc: &mut AkDesignDocument,
    target_nodes: &BTreeSet<NodeId>,
    target_pages: &BTreeSet<NodeId>,
) -> BTreeMap<NodeId, NodeId> {
    let mut used = BTreeSet::new();
    for page in &doc.pages {
        if !target_pages.contains(&page.id) {
            used.insert(page.id.0.clone());
        }
    }
    for key in doc.nodes.keys() {
        if !target_nodes.contains(key) {
            used.insert(key.0.clone());
        }
    }

    let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();

    for page in &mut doc.pages {
        if target_pages.contains(&page.id) {
            let old = page.id.clone();
            let base = slugify_text(&page.name, "page");
            let assigned = allocate_unique_id(&base, &mut used);
            let new_id = NodeId::new(assigned);
            page.id = new_id.clone();
            remap.insert(old, new_id);
        }
    }

    let ordered_ids = collect_node_order(doc);
    for old_id in ordered_ids {
        if !target_nodes.contains(&old_id) {
            continue;
        }
        let Some(node) = doc.nodes.get(&old_id) else {
            continue;
        };
        let base = slugify_id(&node.name, node.kind);
        let assigned = allocate_unique_id(&base, &mut used);
        remap.insert(old_id, NodeId::new(assigned));
    }

    if remap.is_empty() {
        for (key, node) in &mut doc.nodes {
            if node.source_id.is_none() && is_valid_source_id(key.as_str()) {
                node.source_id = Some(SourceId::new_unchecked(key.as_str()));
            }
        }
        return remap;
    }

    for page in &mut doc.pages {
        for root_id in &mut page.root_children {
            if let Some(mapped) = remap.get(root_id) {
                *root_id = mapped.clone();
            }
        }
    }

    let old_nodes = std::mem::take(&mut doc.nodes);
    let mut new_nodes = BTreeMap::new();
    for (old_key, mut node) in old_nodes {
        let new_key = remap.get(&old_key).cloned().unwrap_or(old_key);
        node.id = new_key.clone();
        if is_valid_source_id(new_key.as_str()) {
            node.source_id = Some(SourceId::new_unchecked(new_key.as_str()));
        }
        if let Some(parent) = &mut node.parent
            && let Some(mapped) = remap.get(parent)
        {
            *parent = mapped.clone();
        }
        for child in &mut node.children {
            if let Some(mapped) = remap.get(child) {
                *child = mapped.clone();
            }
        }
        if let Some(comp) = &mut node.component_id
            && let Some(mapped) = remap.get(comp)
        {
            *comp = mapped.clone();
        }
        new_nodes.insert(new_key, node);
    }
    doc.nodes = new_nodes;

    let old_cc = std::mem::take(&mut doc.code_connect);
    let mut new_cc = BTreeMap::new();
    for (old_k, mut entry) in old_cc {
        let lookup = NodeId::new(old_k.as_str());
        if let Some(mapped) = remap.get(&lookup) {
            entry.node_id = mapped.0.clone();
            new_cc.insert(mapped.0.clone(), entry);
        } else {
            new_cc.insert(old_k, entry);
        }
    }
    doc.code_connect = new_cc;

    remap
}

fn is_missing_id(id: &str, check_valid: bool) -> bool {
    id.is_empty() || id.starts_with(MISSING_ID_PREFIX) || (check_valid && !is_valid_source_id(id))
}

fn needs_node_id(key: &NodeId, node: &NodeRecord) -> bool {
    let s = key.as_str();
    s.is_empty()
        || s.starts_with(MISSING_ID_PREFIX)
        || (node.source_id.is_none() && !is_valid_source_id(s))
}

fn collect_node_order(doc: &AkDesignDocument) -> Vec<NodeId> {
    let mut order = Vec::with_capacity(doc.nodes.len());
    let mut visited = BTreeSet::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            dfs_order(doc, root_id, &mut visited, &mut order);
        }
    }
    for key in doc.nodes.keys() {
        if !visited.contains(key) {
            dfs_order(doc, key, &mut visited, &mut order);
        }
    }
    order
}

fn dfs_order(
    doc: &AkDesignDocument,
    id: &NodeId,
    visited: &mut BTreeSet<NodeId>,
    order: &mut Vec<NodeId>,
) {
    if !visited.insert(id.clone()) {
        return;
    }
    if let Some(node) = doc.nodes.get(id) {
        order.push(id.clone());
        for child in &node.children {
            dfs_order(doc, child, visited, order);
        }
    }
}

fn slugify_id(name: &str, kind: NodeKind) -> String {
    let fallback = node_kind_slug(kind);
    slugify_text(name, fallback)
}

fn slugify_text(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        return fallback.to_owned();
    }
    if !out.as_bytes()[0].is_ascii_lowercase() {
        return format!("{fallback}-{out}");
    }
    out
}

fn allocate_unique_id(base: &str, used: &mut BTreeSet<String>) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut idx = 2usize;
    loop {
        let candidate = format!("{base}-{idx}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

fn node_kind_slug(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Document => "document",
        NodeKind::Canvas => "page",
        NodeKind::Section => "section",
        NodeKind::Frame => "frame",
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
    }
}

fn format_inner(
    doc: &AkDesignDocument,
    preservation_ref: Option<&str>,
    uses: &[UseDecl],
    slots: &BTreeMap<NodeId, Vec<SlotDecl>>,
    slot_fills: &BTreeMap<NodeId, Vec<SlotFill>>,
    spans: &BTreeMap<NodeId, SourceSpan>,
    kind: ModuleKind,
) -> String {
    let mut out = String::new();
    let mut sorted_uses: Vec<&UseDecl> = uses.iter().collect();
    sorted_uses.sort_by(|a, b| {
        a.alias
            .cmp(&b.alias)
            .then_with(|| a.module_path.cmp(&b.module_path))
    });

    for u in &sorted_uses {
        let _ = write!(out, "use \"{}\" as ", escape_str(&u.module_path));
        write_ident_or_string(&mut out, &u.alias);
        out.push('\n');
    }

    let wrap_in_design = kind == ModuleKind::SingleFile
        || !doc.name.is_empty()
        || doc.version != 0
        || doc.color_profile != DocumentColorProfile::Srgb;

    if !sorted_uses.is_empty() && wrap_in_design {
        out.push('\n');
    }

    let base_indent = if wrap_in_design {
        let _ = write!(
            out,
            "design \"{}\" version={}",
            escape_str(&doc.name),
            doc.version
        );
        if doc.color_profile == DocumentColorProfile::DisplayP3 {
            out.push_str(" color-profile=display-p3");
        }
        out.push_str(" {\n");
        1
    } else {
        0
    };

    let mut had_section = false;

    if let Some(pres) = preservation_ref {
        push_indent(&mut out, base_indent);
        let _ = writeln!(out, "preservation \"{}\"", escape_str(pres));
        had_section = true;
    }

    for collection in doc.collections.values() {
        if had_section {
            out.push('\n');
        }
        if kind == ModuleKind::Theme {
            format_theme_collection(&mut out, collection, base_indent);
        } else {
            format_collection(&mut out, collection, base_indent);
        }
        had_section = true;
    }

    if !doc.styles.is_empty() {
        if had_section {
            out.push('\n');
        }
        format_styles(&mut out, &doc.styles, base_indent);
        had_section = true;
    }

    if !doc.code_connect.is_empty() {
        if had_section {
            out.push('\n');
        }
        for entry in doc.code_connect.values() {
            format_code_connect(&mut out, entry, base_indent);
        }
        had_section = true;
    }

    let ctx = FormatCtx {
        doc,
        slots,
        slot_fills,
    };

    if doc.pages.len() == 1 && is_implicit_default_page(&doc.pages[0], kind, spans) {
        if had_section {
            out.push('\n');
        }
        for root_id in &doc.pages[0].root_children {
            if let Some(node) = doc.nodes.get(root_id) {
                format_node(&mut out, &ctx, node, base_indent, None);
            }
        }
    } else if !doc.pages.is_empty() {
        if had_section {
            out.push('\n');
        }
        for (idx, page) in doc.pages.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            format_page(&mut out, &ctx, page, base_indent);
        }
    } else if !doc.nodes.is_empty() {
        let mut roots: Vec<&NodeRecord> =
            doc.nodes.values().filter(|n| n.parent.is_none()).collect();
        roots.sort_by(|a, b| a.order_key.cmp(&b.order_key).then_with(|| a.id.cmp(&b.id)));
        if !roots.is_empty() {
            if had_section {
                out.push('\n');
            }
            for node in roots {
                format_node(&mut out, &ctx, node, base_indent, None);
            }
        }
    }

    if wrap_in_design {
        out.push_str("}\n");
    } else if !out.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }

    out
}

struct FormatCtx<'a> {
    doc: &'a AkDesignDocument,
    slots: &'a BTreeMap<NodeId, Vec<SlotDecl>>,
    slot_fills: &'a BTreeMap<NodeId, Vec<SlotFill>>,
}

pub(crate) fn is_synthetic_default_page_id(id: &str) -> bool {
    if id == IMPLICIT_PAGE_ID {
        return true;
    }
    let Some(suffix) = id.strip_prefix("page.default-") else {
        return false;
    };
    !suffix.is_empty()
        && !suffix.starts_with('0')
        && suffix.bytes().all(|b| b.is_ascii_digit())
        && suffix.parse::<usize>().is_ok_and(|n| n >= 2)
}

fn is_implicit_default_page(
    page: &PageMeta,
    kind: ModuleKind,
    spans: &BTreeMap<NodeId, SourceSpan>,
) -> bool {
    let valid_id = if spans.is_empty() {
        page.id.as_str() == IMPLICIT_PAGE_ID
    } else {
        is_synthetic_default_page_id(page.id.as_str())
    };
    valid_id
        && page.name == IMPLICIT_PAGE_NAME
        && page.background.is_none()
        && !page.root_children.is_empty()
        && kind != ModuleKind::Page
        && !spans.contains_key(&page.id)
}

fn variable_type_kw(var_type: VariableType) -> &'static str {
    match var_type {
        VariableType::Color => "color",
        VariableType::Float => "float",
        VariableType::String => "string",
        VariableType::Boolean => "bool",
    }
}

fn format_theme_override_mode<'a>(
    out: &mut String,
    col: &'a VariableCollection,
    mode_name: &str,
    indent: usize,
    emitted_descriptions: &mut BTreeSet<&'a str>,
) {
    push_indent(out, indent);
    let _ = write!(out, "theme-override \"{}\" mode=", escape_str(&col.name));
    write_ident_or_string(out, mode_name);
    out.push_str(" {\n");
    for var in col.variables.values() {
        let Some(val) = var.values_by_mode.get(mode_name) else {
            continue;
        };
        push_indent(out, indent + 1);
        let type_kw = variable_type_kw(var.var_type);
        let _ = write!(out, "{type_kw} ");
        write_ident_or_string(out, &var.name);
        out.push_str(" = ");
        format_variable_value(out, val, &col.name);
        if let Some(desc) = &var.description
            && emitted_descriptions.insert(var.name.as_str())
        {
            let _ = write!(out, " description=\"{}\"", escape_str(desc));
        }
        out.push('\n');
    }
    push_indent(out, indent);
    out.push_str("}\n");
}

fn format_theme_collection(out: &mut String, col: &VariableCollection, indent: usize) {
    let has_valueless = col.variables.values().any(|v| v.values_by_mode.is_empty());
    let default_is_first =
        col.default_mode.is_empty() || col.modes.first().is_none_or(|m| m.name == col.default_mode);
    let has_any_mode = !col.modes.is_empty() || !col.default_mode.is_empty();

    if !has_valueless && default_is_first && has_any_mode {
        let mut mode_names: Vec<&str> = Vec::new();
        for m in &col.modes {
            if !mode_names.contains(&m.name.as_str()) {
                mode_names.push(m.name.as_str());
            }
        }
        for var in col.variables.values() {
            for mode_name in var.values_by_mode.keys() {
                if !mode_names.contains(&mode_name.as_str()) {
                    mode_names.push(mode_name.as_str());
                }
            }
        }
        if mode_names.is_empty() && !col.default_mode.is_empty() {
            mode_names.push(col.default_mode.as_str());
        }

        let mut emitted_descriptions = BTreeSet::new();
        for (idx, mode_name) in mode_names.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            format_theme_override_mode(out, col, mode_name, indent, &mut emitted_descriptions);
        }
        return;
    }

    let last_mode = col.modes.last().map(|m| m.name.as_str());
    let can_split_last = col.modes.len() >= 2
        && last_mode.is_some_and(|lm| lm != col.default_mode)
        && col.variables.values().all(|v| {
            v.values_by_mode
                .keys()
                .all(|k| col.modes.iter().any(|m| m.name == *k))
        });

    if let Some(override_mode) = last_mode.filter(|_| can_split_last) {
        format_collection_with_filter(out, col, indent, Some(override_mode));
        out.push('\n');
        let mut emitted_descriptions: BTreeSet<&str> = col
            .variables
            .values()
            .filter(|v| {
                v.values_by_mode.is_empty()
                    || v.values_by_mode.keys().any(|m| m.as_str() != override_mode)
            })
            .map(|v| v.name.as_str())
            .collect();
        format_theme_override_mode(out, col, override_mode, indent, &mut emitted_descriptions);
    } else {
        format_collection(out, col, indent);
        out.push('\n');
        let marker_mode = last_mode
            .or_else(|| (!col.default_mode.is_empty()).then_some(col.default_mode.as_str()))
            .unwrap_or("default");
        push_indent(out, indent);
        let _ = write!(out, "theme-override \"{}\" mode=", escape_str(&col.name));
        write_ident_or_string(out, marker_mode);
        out.push_str(" {\n");
        push_indent(out, indent);
        out.push_str("}\n");
    }
}

fn format_collection(out: &mut String, col: &VariableCollection, indent: usize) {
    format_collection_with_filter(out, col, indent, None);
}

fn format_collection_with_filter(
    out: &mut String,
    col: &VariableCollection,
    indent: usize,
    excluded_mode: Option<&str>,
) {
    push_indent(out, indent);
    let _ = write!(out, "tokens \"{}\"", escape_str(&col.name));
    let visible_modes: Vec<&str> = col
        .modes
        .iter()
        .map(|m| m.name.as_str())
        .filter(|name| Some(*name) != excluded_mode)
        .collect();
    if !visible_modes.is_empty() {
        out.push_str(" modes=[");
        for (i, mode_name) in visible_modes.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_ident_or_string(out, mode_name);
        }
        out.push(']');
        if !col.default_mode.is_empty() && visible_modes[0] != col.default_mode {
            out.push_str(" default=");
            write_ident_or_string(out, &col.default_mode);
        }
    }
    out.push_str(" {\n");

    let default_mode = if !col.default_mode.is_empty() {
        col.default_mode.as_str()
    } else if let Some(first) = visible_modes.first() {
        *first
    } else {
        "default"
    };

    for var in col.variables.values() {
        if let Some(excluded) = excluded_mode
            && !var.values_by_mode.is_empty()
            && var.values_by_mode.keys().all(|m| m.as_str() == excluded)
        {
            continue;
        }
        push_indent(out, indent + 1);
        let type_kw = variable_type_kw(var.var_type);
        let _ = write!(out, "{type_kw} ");
        write_ident_or_string(out, &var.name);
        if Some(default_mode) != excluded_mode
            && let Some(val) = var.values_by_mode.get(default_mode)
        {
            out.push_str(" = ");
            format_variable_value(out, val, &col.name);
        }
        for (mode_name, val) in &var.values_by_mode {
            if mode_name == default_mode || Some(mode_name.as_str()) == excluded_mode {
                continue;
            }
            out.push(' ');
            write_ident_or_string(out, mode_name);
            out.push('=');
            format_variable_value(out, val, &col.name);
        }
        if let Some(desc) = &var.description {
            let _ = write!(out, " description=\"{}\"", escape_str(desc));
        }
        out.push('\n');
    }

    push_indent(out, indent);
    out.push_str("}\n");
}

fn format_variable_value(out: &mut String, val: &VariableValue, current_collection: &str) {
    match val {
        VariableValue::Color(c) => out.push_str(&format_color(*c)),
        VariableValue::Float(v) => out.push_str(&fmt_f32(*v)),
        VariableValue::String(s) => {
            let _ = write!(out, "\"{}\"", escape_str(s));
        }
        VariableValue::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        VariableValue::Alias { collection, name } => {
            if collection == current_collection && is_valid_ref_name(name) {
                let _ = write!(out, "${name}");
            } else {
                let _ = write!(
                    out,
                    "alias(\"{}\", \"{}\")",
                    escape_str(collection),
                    escape_str(name)
                );
            }
        }
    }
}

fn format_styles(out: &mut String, styles: &BTreeMap<String, SharedStyle>, indent: usize) {
    push_indent(out, indent);
    out.push_str("styles {\n");
    for style in styles.values() {
        push_indent(out, indent + 1);
        match style.kind {
            SharedStyleKind::Paint => {
                let _ = write!(out, "paint \"{}\"", escape_str(&style.name));
                if style.paints.len() == 1
                    && let Some(inline) = inline_solid_paint(&style.paints[0])
                {
                    let _ = writeln!(out, " fill={inline}");
                } else if style.paints.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(" {\n");
                    for paint in &style.paints {
                        format_fill_directive(out, paint, indent + 2);
                    }
                    push_indent(out, indent + 1);
                    out.push_str("}\n");
                }
            }
            SharedStyleKind::Text => {
                let _ = write!(out, "text \"{}\"", escape_str(&style.name));
                if let Some(ts) = &style.text_style {
                    format_text_style_attrs(out, ts, true, true);
                }
                out.push('\n');
            }
            SharedStyleKind::Effect => {
                let _ = write!(out, "effect \"{}\"", escape_str(&style.name));
                if style.effects.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(" {\n");
                    for effect in &style.effects {
                        format_effect_directive(out, effect, indent + 2);
                    }
                    push_indent(out, indent + 1);
                    out.push_str("}\n");
                }
            }
            SharedStyleKind::Grid => {
                let _ = writeln!(out, "grid \"{}\"", escape_str(&style.name));
            }
        }
    }
    push_indent(out, indent);
    out.push_str("}\n");
}

fn format_code_connect(out: &mut String, entry: &CodeConnectEntry, indent: usize) {
    push_indent(out, indent);
    let label = match &entry.label {
        CodeConnectLabel::Gpui => "GPUI",
        CodeConnectLabel::React => "React",
        CodeConnectLabel::SwiftUi => "SwiftUI",
        CodeConnectLabel::KotlinCompose => "KotlinCompose",
        CodeConnectLabel::Custom(s) => s.as_str(),
    };
    let _ = write!(
        out,
        "code-connect \"{}\" source=\"{}\" component=\"{}\" label=\"{}\"",
        escape_str(&entry.node_id),
        escape_str(&entry.source),
        escape_str(&entry.component_name),
        escape_str(label)
    );
    if entry.prop_map.is_empty() {
        out.push('\n');
    } else {
        out.push_str(" {\n");
        for (k, v) in &entry.prop_map {
            push_indent(out, indent + 1);
            let _ = writeln!(out, "prop \"{}\" = \"{}\"", escape_str(k), escape_str(v));
        }
        push_indent(out, indent);
        out.push_str("}\n");
    }
}

fn format_page(out: &mut String, ctx: &FormatCtx<'_>, page: &PageMeta, indent: usize) {
    push_indent(out, indent);
    let _ = write!(
        out,
        "page \"{}\" id=\"{}\"",
        escape_str(&page.name),
        escape_str(page.id.as_str())
    );
    if let Some(bg) = page.background {
        let _ = write!(out, " bg={}", format_color(bg));
    }
    if page.root_children.is_empty() {
        out.push_str(" {}\n");
    } else {
        out.push_str(" {\n");
        for root_id in &page.root_children {
            if let Some(node) = ctx.doc.nodes.get(root_id) {
                format_node(out, ctx, node, indent + 1, None);
            }
        }
        push_indent(out, indent);
        out.push_str("}\n");
    }
}

fn format_node(
    out: &mut String,
    ctx: &FormatCtx<'_>,
    node: &NodeRecord,
    indent: usize,
    enclosing_slot: Option<&str>,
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
        if vec_data.path_commands.is_empty()
            && vec_data.path_winding_rules.is_empty()
            && vec_data.stroke_path_commands.is_empty()
            && vec_data.baked_stroke_paths.is_empty()
            && vec_data.baked_stroke_windings.is_empty()
            && vec_data.winding_rule.is_none()
            && vec_data.network_blob_index.is_none()
            && vec_data.fill_geometry_blobs.is_empty()
            && vec_data.stroke_geometry_blobs.is_empty()
        {
            out.push_str(" paths=[]");
        } else if vec_data.path_commands.len() == 1 {
            let _ = write!(out, " path=\"{}\"", escape_str(&vec_data.path_commands[0]));
        } else if !vec_data.path_commands.is_empty() {
            out.push_str(" paths=[");
            for (i, cmd) in vec_data.path_commands.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "\"{}\"", escape_str(cmd));
            }
            out.push(']');
        }
        if !vec_data.path_winding_rules.is_empty() {
            out.push_str(" path-windings=[");
            for (i, rule) in vec_data.path_winding_rules.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "\"{}\"", escape_str(rule));
            }
            out.push(']');
        }
        if vec_data.stroke_path_commands.len() == 1 {
            let _ = write!(
                out,
                " stroke-path=\"{}\"",
                escape_str(&vec_data.stroke_path_commands[0])
            );
        } else if !vec_data.stroke_path_commands.is_empty() {
            out.push_str(" stroke-paths=[");
            for (i, cmd) in vec_data.stroke_path_commands.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "\"{}\"", escape_str(cmd));
            }
            out.push(']');
        }
        if vec_data.baked_stroke_paths.len() == 1 {
            let _ = write!(
                out,
                " baked-stroke-path=\"{}\"",
                escape_str(&vec_data.baked_stroke_paths[0])
            );
        } else if !vec_data.baked_stroke_paths.is_empty() {
            out.push_str(" baked-stroke-paths=[");
            for (i, cmd) in vec_data.baked_stroke_paths.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "\"{}\"", escape_str(cmd));
            }
            out.push(']');
        }
        if !vec_data.baked_stroke_windings.is_empty() {
            out.push_str(" baked-stroke-windings=[");
            for (i, rule) in vec_data.baked_stroke_windings.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "\"{}\"", escape_str(rule));
            }
            out.push(']');
        }
        if let Some(winding) = &vec_data.winding_rule {
            let _ = write!(out, " winding=\"{}\"", escape_str(winding));
        }
        if let Some(idx) = vec_data.network_blob_index {
            let _ = write!(out, " vector-network-blob={idx}");
        }
        if !vec_data.fill_geometry_blobs.is_empty() {
            out.push_str(" fill-geometry-blobs=[");
            for (i, idx) in vec_data.fill_geometry_blobs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{idx}");
            }
            out.push(']');
        }
        if !vec_data.stroke_geometry_blobs.is_empty() {
            out.push_str(" stroke-geometry-blobs=[");
            for (i, idx) in vec_data.stroke_geometry_blobs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{idx}");
            }
            out.push(']');
        }
    }
    if let Some(slot) = &node.slot_name
        && enclosing_slot != Some(slot.as_str())
    {
        let _ = write!(out, " slot=\"{}\"", escape_str(slot));
    }
    if !node.visible {
        out.push_str(" visible=false");
    }
    if node.locked {
        out.push_str(" locked=true");
    }
    if normalize_f32(node.opacity) != 1.0 {
        let _ = write!(out, " opacity={}", fmt_f32(node.opacity));
    }
    if node.blend_mode != BlendMode::PassThrough {
        let _ = write!(out, " blend={}", fmt_blend_mode(node.blend_mode));
    }
    if node.clips_content {
        out.push_str(" clip=true");
    }
    if node.is_mask {
        let mk = node.mask_kind.unwrap_or(MaskKind::Alpha);
        let _ = write!(out, " mask={}", fmt_mask_kind(mk));
    }

    format_transform_attrs(out, node.transform);
    format_size_attrs(out, node);

    if normalize_f32(node.rotation) != 0.0 {
        let _ = write!(out, " rotation={}", fmt_f32(node.rotation));
    }
    if node.flip_x {
        out.push_str(" flip-x=true");
    }
    if node.flip_y {
        out.push_str(" flip-y=true");
    }
    if let Some(v) = node.min_width {
        let _ = write!(out, " min-w={}", fmt_f32(v));
    }
    if let Some(v) = node.max_width {
        let _ = write!(out, " max-w={}", fmt_f32(v));
    }
    if let Some(v) = node.min_height {
        let _ = write!(out, " min-h={}", fmt_f32(v));
    }
    if let Some(v) = node.max_height {
        let _ = write!(out, " max-h={}", fmt_f32(v));
    }
    if node.constraints.horizontal != ConstraintAxis::Min {
        let _ = write!(
            out,
            " constraints-h={}",
            fmt_constraint_axis(node.constraints.horizontal)
        );
    }
    if node.constraints.vertical != ConstraintAxis::Min {
        let _ = write!(
            out,
            " constraints-v={}",
            fmt_constraint_axis(node.constraints.vertical)
        );
    }
    if normalize_f32(node.layout_grow) != 0.0 {
        let _ = write!(out, " grow={}", fmt_f32(node.layout_grow));
    }
    if let Some(align) = node.align_self {
        let _ = write!(out, " align-self={}", fmt_align(align));
    }
    if node.layout_positioning_absolute {
        out.push_str(" position=absolute");
    }
    if let Some(gp) = node.grid_placement {
        if let Some(r) = gp.row {
            let _ = write!(out, " grid-row={r}");
        }
        if let Some(c) = gp.col {
            let _ = write!(out, " grid-col={c}");
        }
        if gp.row_span != 1 {
            let _ = write!(out, " row-span={}", gp.row_span);
        }
        if gp.col_span != 1 {
            let _ = write!(out, " col-span={}", gp.col_span);
        }
    }

    if let Some(al) = &node.auto_layout {
        format_auto_layout_attrs(out, al);
    }

    let mut emitted_bindings: BTreeSet<&str> = BTreeSet::new();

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
        || !node.effects.is_empty()
        || !node.pinned_modes.is_empty()
        || !custom_style_refs.is_empty()
        || !remaining_bindings.is_empty()
        || !node.component_props.is_empty()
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

    for paint in extra_fills {
        format_fill_directive(out, paint, child_indent);
    }
    for stroke in &node.strokes {
        format_stroke_directive(out, stroke, child_indent);
    }
    for effect in &node.effects {
        format_effect_directive(out, effect, child_indent);
    }
    for (col_name, mode_name) in &node.pinned_modes {
        push_indent(out, child_indent);
        out.push_str("mode ");
        write_ident_or_string(out, col_name);
        out.push_str(" = ");
        write_ident_or_string(out, mode_name);
        out.push('\n');
    }
    for (k, v) in &custom_style_refs {
        push_indent(out, child_indent);
        out.push_str("style ");
        write_ident_or_string(out, k);
        out.push_str(" = ");
        if is_valid_ref_name(v) {
            let _ = writeln!(out, "@{v}");
        } else {
            let _ = writeln!(out, "\"{}\"", escape_str(v));
        }
    }
    for (field, token) in &remaining_bindings {
        push_indent(out, child_indent);
        out.push_str("bind ");
        write_ident_or_string(out, field);
        out.push_str(" = ");
        if is_valid_ref_name(token) {
            let _ = writeln!(out, "${token}");
        } else {
            let _ = writeln!(out, "\"{}\"", escape_str(token));
        }
    }
    for prop in node.component_props.values() {
        format_component_prop(out, prop, child_indent);
    }
    for ov in &node.instance_overrides {
        format_instance_override(out, ov, child_indent);
    }
    for run in text_runs {
        push_indent(out, child_indent);
        let _ = write!(out, "span start={} end={}", run.start, run.end);
        format_text_style_attrs(out, &run.style, true, true);
        out.push('\n');
    }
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

    let emit_empty_fill =
        |out: &mut String, emitted: &mut [bool], fill_idx: usize, empty: &SlotFill| {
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
                    push_indent(out, child_indent);
                    let _ = writeln!(out, "slot \"{}\" {{", escape_str(sname));
                    for idx in pending {
                        emitted[idx] = true;
                        if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                            format_node(out, ctx, slot_child, child_indent + 1, Some(sname));
                        }
                    }
                    push_indent(out, child_indent);
                    out.push_str("}\n");
                    return;
                }
            }
            push_indent(out, child_indent);
            let _ = writeln!(out, "slot \"{}\"", escape_str(sname));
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
                    emit_empty_fill(out, &mut emitted, fill_cursor + k, empty);
                }
                fill_cursor = abs_k + 1;
                node_slot_fills[abs_k].children.len()
            } else {
                for empty in &node_slots[slot_cursor..abs_k] {
                    if empty.default_children.is_empty() {
                        push_indent(out, child_indent);
                        let _ = writeln!(out, "slot \"{}\"", escape_str(&empty.name));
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
            push_indent(out, child_indent);
            let _ = writeln!(out, "slot \"{}\" {{", escape_str(slot_name));
            for idx in grouped_indices {
                emitted[idx] = true;
                if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                    format_node(out, ctx, slot_child, child_indent + 1, Some(slot_name));
                }
            }
            push_indent(out, child_indent);
            out.push_str("}\n");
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
                push_indent(out, child_indent);
                let _ = writeln!(out, "slot \"{}\" {{", escape_str(slot_name));
                for idx in grouped_indices {
                    emitted[idx] = true;
                    if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                        format_node(out, ctx, slot_child, child_indent + 1, Some(slot_name));
                    }
                }
                push_indent(out, child_indent);
                out.push_str("}\n");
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
                push_indent(out, child_indent);
                let _ = writeln!(out, "slot \"{}\" {{", escape_str(slot_name));
                for idx in grouped_indices {
                    emitted[idx] = true;
                    if let Some(slot_child) = ctx.doc.nodes.get(&node.children[idx]) {
                        format_node(out, ctx, slot_child, child_indent + 1, Some(slot_name));
                    }
                }
                push_indent(out, child_indent);
                out.push_str("}\n");
                i = j;
            }
        } else {
            emitted[i] = true;
            format_node(out, ctx, child, child_indent, None);
            i += 1;
        }
    }
    for empty in &node_slots[slot_cursor..] {
        if empty.default_children.is_empty() {
            push_indent(out, child_indent);
            let _ = writeln!(out, "slot \"{}\"", escape_str(&empty.name));
        }
    }
    for (k, empty) in node_slot_fills[fill_cursor..].iter().enumerate() {
        emit_empty_fill(out, &mut emitted, fill_cursor + k, empty);
    }

    push_indent(out, indent);
    out.push_str("}\n");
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

fn format_transform_attrs(out: &mut String, t: Transform2D) {
    let linear_identity = normalize_f32(t.m00) == 1.0
        && normalize_f32(t.m01) == 0.0
        && normalize_f32(t.m10) == 0.0
        && normalize_f32(t.m11) == 1.0;
    if linear_identity {
        if normalize_f32(t.m02) != 0.0 {
            let _ = write!(out, " x={}", fmt_f32(t.m02));
        }
        if normalize_f32(t.m12) != 0.0 {
            let _ = write!(out, " y={}", fmt_f32(t.m12));
        }
    } else {
        let _ = write!(
            out,
            " transform=[{}, {}, {}, {}, {}, {}]",
            fmt_f32(t.m00),
            fmt_f32(t.m01),
            fmt_f32(t.m02),
            fmt_f32(t.m10),
            fmt_f32(t.m11),
            fmt_f32(t.m12)
        );
    }
}

fn format_size_attrs(out: &mut String, node: &NodeRecord) {
    if node.kind == NodeKind::Icon
        && node.layout_sizing_h == SizingMode::Fixed
        && node.layout_sizing_v == SizingMode::Fixed
        && normalize_f32(node.width) == normalize_f32(node.height)
        && normalize_f32(node.width) != 0.0
    {
        let _ = write!(out, " size={}", fmt_f32(node.width));
        return;
    }

    match node.layout_sizing_h {
        SizingMode::Fixed => {
            if normalize_f32(node.width) != 0.0 {
                let _ = write!(out, " w={}", fmt_f32(node.width));
            }
        }
        SizingMode::Hug => {
            out.push_str(" w=hug");
            if normalize_f32(node.width) != 0.0 {
                let _ = write!(out, " width={}", fmt_f32(node.width));
            }
        }
        SizingMode::Fill => {
            out.push_str(" w=fill");
            if normalize_f32(node.width) != 0.0 {
                let _ = write!(out, " width={}", fmt_f32(node.width));
            }
        }
    }

    match node.layout_sizing_v {
        SizingMode::Fixed => {
            if normalize_f32(node.height) != 0.0 {
                let _ = write!(out, " h={}", fmt_f32(node.height));
            }
        }
        SizingMode::Hug => {
            out.push_str(" h=hug");
            if normalize_f32(node.height) != 0.0 {
                let _ = write!(out, " height={}", fmt_f32(node.height));
            }
        }
        SizingMode::Fill => {
            out.push_str(" h=fill");
            if normalize_f32(node.height) != 0.0 {
                let _ = write!(out, " height={}", fmt_f32(node.height));
            }
        }
    }
}

fn format_auto_layout_attrs(out: &mut String, al: &AutoLayout) {
    let mode_str = match al.mode {
        LayoutMode::None => "none",
        LayoutMode::Horizontal => "row",
        LayoutMode::Vertical => "column",
        LayoutMode::Grid => "grid",
    };
    let _ = write!(out, " layout={mode_str}");
    if al.wrap {
        out.push_str(" wrap=true");
    }
    if al.justify != Justify::Start {
        let _ = write!(out, " justify={}", fmt_justify(al.justify));
    }
    if al.align_items != Align::Start {
        let _ = write!(out, " items={}", fmt_align(al.align_items));
    }
    if let Some(ac) = al.align_content {
        let _ = write!(out, " align-content={}", fmt_align(ac));
    }
    if normalize_f32(al.gap) != 0.0 {
        let _ = write!(out, " gap={}", fmt_f32(al.gap));
    }
    if let Some(spacing) = al.counter_axis_spacing {
        let _ = write!(out, " row-gap={}", fmt_f32(spacing));
    }
    let p = al.padding;
    let (t, r, b, l) = (
        normalize_f32(p.top),
        normalize_f32(p.right),
        normalize_f32(p.bottom),
        normalize_f32(p.left),
    );
    if t != 0.0 || r != 0.0 || b != 0.0 || l != 0.0 {
        if t == r && r == b && b == l {
            let _ = write!(out, " p={}", fmt_f32(t));
        } else if t == b && l == r {
            if l != 0.0 {
                let _ = write!(out, " px={}", fmt_f32(l));
            }
            if t != 0.0 {
                let _ = write!(out, " py={}", fmt_f32(t));
            }
        } else {
            let _ = write!(
                out,
                " padding=[{}, {}, {}, {}]",
                fmt_f32(t),
                fmt_f32(r),
                fmt_f32(b),
                fmt_f32(l)
            );
        }
    }
    if al.reverse_z_index {
        out.push_str(" reverse-z=true");
    }
    if al.strokes_included_in_layout {
        out.push_str(" strokes-in-layout=true");
    }
    if !al.grid_columns.is_empty() {
        out.push_str(" cols=[");
        format_grid_tracks(out, &al.grid_columns);
        out.push(']');
    }
    if !al.grid_rows.is_empty() {
        out.push_str(" rows=[");
        format_grid_tracks(out, &al.grid_rows);
        out.push(']');
    }
}

fn format_grid_tracks(out: &mut String, tracks: &[GridTrack]) {
    for (i, track) in tracks.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        match *track {
            GridTrack::Fixed(v) => out.push_str(&fmt_f32(v)),
            GridTrack::Fr(v) => {
                let _ = write!(out, "{}fr", fmt_f32(v));
            }
            GridTrack::Auto => out.push_str("auto"),
            GridTrack::Hug => out.push_str("hug"),
        }
    }
}

fn format_radius_attrs<'a>(
    out: &mut String,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
) {
    let r = node.corner_radii;
    let is_zero = normalize_f32(r.top_left) == 0.0
        && normalize_f32(r.top_right) == 0.0
        && normalize_f32(r.bottom_right) == 0.0
        && normalize_f32(r.bottom_left) == 0.0;
    if is_zero {
        if let Some(tok) = node.variable_bindings.fields.get("corner_radii")
            && is_valid_ref_name(tok)
        {
            let _ = write!(out, " radius=${tok}");
            emitted_bindings.insert("corner_radii");
        }
        return;
    }
    let CornerRadii {
        top_left: tl,
        top_right: tr,
        bottom_right: br,
        bottom_left: bl,
    } = r;
    if normalize_f32(tl) == normalize_f32(tr)
        && normalize_f32(tr) == normalize_f32(br)
        && normalize_f32(br) == normalize_f32(bl)
    {
        let _ = write!(out, " radius={}", fmt_f32(tl));
    } else {
        let _ = write!(
            out,
            " radius=[{}, {}, {}, {}]",
            fmt_f32(tl),
            fmt_f32(tr),
            fmt_f32(br),
            fmt_f32(bl)
        );
    }
}

fn format_text_attrs<'a>(
    out: &mut String,
    text: &TextData,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
) {
    let ts = &text.default_style;
    let bind_text_color = ts.color.is_none()
        && ts.color_token.as_deref().is_some_and(|tok| {
            is_valid_ref_name(tok)
                && node
                    .variable_bindings
                    .fields
                    .get("text.color")
                    .map(String::as_str)
                    == Some(tok)
        });
    format_text_style_attrs(out, ts, false, bind_text_color);
    if bind_text_color {
        emitted_bindings.insert("text.color");
    }
    if text.align != TextAlign::Left {
        let _ = write!(out, " align={}", fmt_text_align(text.align));
    }
    if text.align_vertical != TextAlignVertical::Top {
        let _ = write!(
            out,
            " align-v={}",
            fmt_text_align_vertical(text.align_vertical)
        );
    }
    if text.auto_resize != TextAutoResize::None {
        let _ = write!(
            out,
            " auto-resize={}",
            fmt_text_auto_resize(text.auto_resize)
        );
    }
    if normalize_f32(text.paragraph_spacing) != 0.0 {
        let _ = write!(
            out,
            " paragraph-spacing={}",
            fmt_f32(text.paragraph_spacing)
        );
    }
    if normalize_f32(text.paragraph_indent) != 0.0 {
        let _ = write!(out, " paragraph-indent={}", fmt_f32(text.paragraph_indent));
    }
    if text.list_style != ListStyle::None {
        let _ = write!(out, " list={}", fmt_list_style(text.list_style));
    }
    if let Some(ml) = text.max_lines {
        let _ = write!(out, " max-lines={ml}");
    }
}

fn format_text_style_attrs(
    out: &mut String,
    ts: &TextStyle,
    emit_defaults: bool,
    allow_color_token_shorthand: bool,
) {
    let def_font = FontSpec::default();
    let _ = write!(out, " font=\"{}\"", escape_str(&ts.font.family));
    if ts.font.style != def_font.style {
        let _ = write!(out, " font-style=\"{}\"", escape_str(&ts.font.style));
    }
    if emit_defaults || ts.font.weight != def_font.weight {
        let _ = write!(out, " weight={}", ts.font.weight);
    }
    if ts.font.italic {
        out.push_str(" italic=true");
    }
    if emit_defaults || normalize_f32(ts.font_size) != 14.0 {
        let _ = write!(out, " size={}", fmt_f32(ts.font_size));
    }
    match ts.line_height {
        LineHeight::Auto => {}
        LineHeight::Pixels(px) => {
            let _ = write!(out, " line-height={}", fmt_f32(px));
        }
        LineHeight::Percent(pct) => {
            let _ = write!(out, " line-height={}%", fmt_f32(pct));
        }
    }
    match ts.letter_spacing {
        LetterSpacing::Pixels(px) if normalize_f32(px) == 0.0 => {}
        LetterSpacing::Pixels(px) => {
            let _ = write!(out, " letter-spacing={}", fmt_f32(px));
        }
        LetterSpacing::Percent(pct) => {
            let _ = write!(out, " letter-spacing={}%", fmt_f32(pct));
        }
    }
    if let Some(c) = ts.color {
        let _ = write!(out, " color={}", format_color(c));
    }
    if let Some(tok) = &ts.color_token {
        if ts.color.is_none() && allow_color_token_shorthand && is_valid_ref_name(tok) {
            let _ = write!(out, " color=${tok}");
        } else if is_valid_ref_name(tok) {
            let _ = write!(out, " color-token=${tok}");
        } else {
            let _ = write!(out, " color-token=\"{}\"", escape_str(tok));
        }
    }
    if ts.text_case != TextCase::Original {
        let _ = write!(out, " case={}", fmt_text_case(ts.text_case));
    }
    if ts.decoration != TextDecoration::None {
        let _ = write!(out, " decoration={}", fmt_text_decoration(ts.decoration));
    }
    if !ts.opentype_features.is_empty() {
        out.push_str(" opentype={");
        for (i, (tag, val)) in ts.opentype_features.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_ident_or_string(out, tag);
            let _ = write!(out, "={val}");
        }
        out.push('}');
    }
}

fn inline_solid_paint(paint: &Paint) -> Option<String> {
    if !paint.visible
        || normalize_f32(paint.opacity) != 1.0
        || paint.blend_mode != BlendMode::Normal
    {
        return None;
    }
    match &paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(tok),
        } if *color == ColorRgba::default() && is_valid_ref_name(tok) => Some(format!("${tok}")),
        PaintKind::Solid {
            color,
            token_ref: None,
        } => Some(format_color(*color)),
        _ => None,
    }
}

fn format_fill_directive(out: &mut String, paint: &Paint, indent: usize) {
    push_indent(out, indent);
    out.push_str("fill ");
    format_paint_body(out, paint);
    out.push('\n');
}

fn format_paint_body(out: &mut String, paint: &Paint) {
    match &paint.kind {
        PaintKind::Solid { color, token_ref } => match token_ref {
            Some(tok) if is_valid_ref_name(tok) => {
                let _ = write!(out, "${tok}");
                if *color != ColorRgba::default() {
                    let _ = write!(out, " color={}", format_color(*color));
                }
            }
            Some(tok) => {
                let _ = write!(
                    out,
                    "solid color={} token=\"{}\"",
                    format_color(*color),
                    escape_str(tok)
                );
            }
            None => {
                out.push_str(&format_color(*color));
            }
        },
        PaintKind::GradientLinear { stops, transform } => {
            format_gradient_paint(out, "linear", stops, *transform);
        }
        PaintKind::GradientRadial { stops, transform } => {
            format_gradient_paint(out, "radial", stops, *transform);
        }
        PaintKind::GradientAngular { stops, transform } => {
            format_gradient_paint(out, "angular", stops, *transform);
        }
        PaintKind::GradientDiamond { stops, transform } => {
            format_gradient_paint(out, "diamond", stops, *transform);
        }
        PaintKind::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
        } => {
            let _ = write!(out, "image \"{}\"", escape_str(asset_hash));
            if *scale_mode != ImageScaleMode::Fill {
                let _ = write!(out, " scale={}", fmt_image_scale_mode(*scale_mode));
            }
            if normalize_f32(*scaling_factor) != 1.0 {
                let _ = write!(out, " scaling-factor={}", fmt_f32(*scaling_factor));
            }
            if let Some(t) = image_transform {
                let _ = write!(
                    out,
                    " transform=[{}, {}, {}, {}, {}, {}]",
                    fmt_f32(t.m00),
                    fmt_f32(t.m01),
                    fmt_f32(t.m02),
                    fmt_f32(t.m10),
                    fmt_f32(t.m11),
                    fmt_f32(t.m12)
                );
            }
            if let Some(f) = filters {
                let _ = write!(
                    out,
                    " filters=[{}, {}, {}, {}, {}, {}, {}]",
                    fmt_f32(f.exposure),
                    fmt_f32(f.contrast),
                    fmt_f32(f.saturation),
                    fmt_f32(f.temperature),
                    fmt_f32(f.tint),
                    fmt_f32(f.highlights),
                    fmt_f32(f.shadows)
                );
            }
        }
        PaintKind::Pattern { raw } => {
            out.push_str("pattern ");
            format_json_value(out, raw);
        }
        PaintKind::Video {
            video_hash,
            poster_hash,
        } => {
            let _ = write!(out, "video \"{}\"", escape_str(video_hash));
            if let Some(poster) = poster_hash {
                let _ = write!(out, " poster=\"{}\"", escape_str(poster));
            }
        }
        PaintKind::Custom { kind, raw } => {
            let _ = write!(out, "custom \"{}\" ", escape_str(kind));
            format_json_value(out, raw);
        }
    }
    if !paint.visible {
        out.push_str(" visible=false");
    }
    if normalize_f32(paint.opacity) != 1.0 {
        let _ = write!(out, " opacity={}", fmt_f32(paint.opacity));
    }
    if paint.blend_mode != BlendMode::Normal {
        let _ = write!(out, " blend={}", fmt_blend_mode(paint.blend_mode));
    }
}

fn format_gradient_paint(
    out: &mut String,
    kind: &str,
    stops: &[GradientStop],
    transform: Transform2D,
) {
    let _ = write!(out, "{kind}(");
    for (i, stop) in stops.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if let Some(tok) = &stop.token_ref
            && is_valid_ref_name(tok)
        {
            let _ = write!(out, "${tok}");
            if stop.color != ColorRgba::default() {
                let _ = write!(out, " {}", format_color(stop.color));
            }
        } else {
            out.push_str(&format_color(stop.color));
        }
        let _ = write!(out, " {}", fmt_f32(stop.position));
    }
    out.push(')');
    if transform != Transform2D::identity() {
        let _ = write!(
            out,
            " transform=[{}, {}, {}, {}, {}, {}]",
            fmt_f32(transform.m00),
            fmt_f32(transform.m01),
            fmt_f32(transform.m02),
            fmt_f32(transform.m10),
            fmt_f32(transform.m11),
            fmt_f32(transform.m12)
        );
    }
}

fn format_stroke_directive(out: &mut String, stroke: &Stroke, indent: usize) {
    push_indent(out, indent);
    out.push_str("stroke ");
    format_paint_body(out, &stroke.paint);
    if normalize_f32(stroke.weight) != 1.0 {
        let _ = write!(out, " weight={}", fmt_f32(stroke.weight));
    }
    if stroke.align != StrokeAlign::Inside {
        let _ = write!(out, " align={}", fmt_stroke_align(stroke.align));
    }
    if stroke.cap != StrokeCap::None {
        let _ = write!(out, " cap={}", fmt_stroke_cap(stroke.cap));
    }
    if stroke.join != StrokeJoin::Miter {
        let _ = write!(out, " join={}", fmt_stroke_join(stroke.join));
    }
    if normalize_f32(stroke.miter_limit) != 4.0 {
        let _ = write!(out, " miter={}", fmt_f32(stroke.miter_limit));
    }
    if !stroke.dash_pattern.is_empty() {
        out.push_str(" dash=[");
        for (i, d) in stroke.dash_pattern.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&fmt_f32(*d));
        }
        out.push(']');
    }
    out.push('\n');
}

fn format_effect_directive(out: &mut String, effect: &Effect, indent: usize) {
    push_indent(out, indent);
    match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node,
        } => {
            let _ = write!(
                out,
                "shadow x={} y={} blur={} spread={} color={}",
                fmt_f32(*offset_x),
                fmt_f32(*offset_y),
                fmt_f32(*radius),
                fmt_f32(*spread),
                format_color(*color)
            );
            if *show_shadow_behind_node {
                out.push_str(" behind=true");
            }
        }
        EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => {
            let _ = write!(
                out,
                "inner-shadow x={} y={} blur={} spread={} color={}",
                fmt_f32(*offset_x),
                fmt_f32(*offset_y),
                fmt_f32(*radius),
                fmt_f32(*spread),
                format_color(*color)
            );
        }
        EffectKind::LayerBlur { radius } => {
            let _ = write!(out, "blur {}", fmt_f32(*radius));
        }
        EffectKind::BackgroundBlur { radius } => {
            let _ = write!(out, "backdrop-blur {}", fmt_f32(*radius));
        }
        EffectKind::Exotic { kind, raw } => {
            let _ = write!(out, "effect-exotic \"{}\" ", escape_str(kind));
            format_json_value(out, raw);
        }
    }
    if !effect.visible {
        out.push_str(" visible=false");
    }
    if effect.blend_mode != BlendMode::Normal {
        let _ = write!(out, " blend={}", fmt_blend_mode(effect.blend_mode));
    }
    out.push('\n');
}

fn format_component_prop(out: &mut String, prop: &ComponentPropDef, indent: usize) {
    push_indent(out, indent);
    let ptype = match prop.prop_type {
        ComponentPropType::Boolean => "boolean",
        ComponentPropType::Text => "text",
        ComponentPropType::InstanceSwap => "instance-swap",
        ComponentPropType::Variant => "variant",
    };
    let _ = write!(
        out,
        "prop \"{}\" type={ptype} default=",
        escape_str(&prop.name)
    );
    format_json_value(out, &prop.default_value);
    if !prop.variant_options.is_empty() {
        out.push_str(" options=[");
        for (i, opt) in prop.variant_options.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "\"{}\"", escape_str(opt));
        }
        out.push(']');
    }
    out.push('\n');
}

fn format_instance_override(out: &mut String, ov: &InstanceOverride, indent: usize) {
    push_indent(out, indent);
    let _ = write!(out, "override \"{}\"", escape_str(&ov.target_path));
    match &ov.value {
        OverrideValue::Text(s) => {
            let _ = writeln!(out, " text=\"{}\"", escape_str(s));
        }
        OverrideValue::Icon(s) => {
            let _ = writeln!(out, " icon=\"{}\"", escape_str(s));
        }
        OverrideValue::ImageAsset(s) => {
            let _ = writeln!(out, " image=\"{}\"", escape_str(s));
        }
        OverrideValue::Visible(b) => {
            let _ = writeln!(out, " visible={b}");
        }
        OverrideValue::Fills(paints) => {
            if paints.len() == 1
                && let Some(inline) = inline_solid_paint(&paints[0])
            {
                let _ = writeln!(out, " fill={inline}");
            } else {
                out.push_str(" {\n");
                for p in paints {
                    format_fill_directive(out, p, indent + 1);
                }
                push_indent(out, indent);
                out.push_str("}\n");
            }
        }
        OverrideValue::Property(val) => {
            out.push_str(" prop=");
            format_json_value(out, val);
            out.push('\n');
        }
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

fn format_color(c: ColorRgba) -> String {
    let c = ColorRgba::new(c.r, c.g, c.b, c.a);
    let hex = c.to_hex_string();
    if ColorRgba::from_hex(&hex) == Some(c) {
        hex
    } else {
        format!(
            "rgba({}, {}, {}, {})",
            fmt_f32(c.r),
            fmt_f32(c.g),
            fmt_f32(c.b),
            fmt_f32(c.a)
        )
    }
}

fn format_json_value(out: &mut String, val: &serde_json::Value) {
    match val {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => {
            let _ = write!(out, "{n}");
        }
        serde_json::Value::String(s) => {
            let _ = write!(out, "\"{}\"", escape_str(s));
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                format_json_value(out, item);
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "\"{}\": ", escape_str(k));
                format_json_value(out, v);
            }
            out.push('}');
        }
    }
}

fn fmt_f32(v: f32) -> String {
    let v = normalize_f32(v);
    format!("{v}")
}

fn escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn write_ident_or_string(out: &mut String, s: &str) {
    if is_valid_bare_ident(s) {
        out.push_str(s);
    } else {
        let _ = write!(out, "\"{}\"", escape_str(s));
    }
}

fn is_valid_bare_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-' || *b == b'.')
}

fn is_valid_ref_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

fn fmt_blend_mode(m: BlendMode) -> &'static str {
    match m {
        BlendMode::PassThrough => "pass-through",
        BlendMode::Normal => "normal",
        BlendMode::Darken => "darken",
        BlendMode::Multiply => "multiply",
        BlendMode::LinearBurn => "linear-burn",
        BlendMode::ColorBurn => "color-burn",
        BlendMode::Lighten => "lighten",
        BlendMode::Screen => "screen",
        BlendMode::LinearDodge => "linear-dodge",
        BlendMode::ColorDodge => "color-dodge",
        BlendMode::Overlay => "overlay",
        BlendMode::SoftLight => "soft-light",
        BlendMode::HardLight => "hard-light",
        BlendMode::Difference => "difference",
        BlendMode::Exclusion => "exclusion",
        BlendMode::Hue => "hue",
        BlendMode::Saturation => "saturation",
        BlendMode::Color => "color",
        BlendMode::Luminosity => "luminosity",
    }
}

fn fmt_mask_kind(m: MaskKind) -> &'static str {
    match m {
        MaskKind::Alpha => "alpha",
        MaskKind::Vector => "vector",
        MaskKind::Luminance => "luminance",
    }
}

fn fmt_constraint_axis(c: ConstraintAxis) -> &'static str {
    match c {
        ConstraintAxis::Min => "min",
        ConstraintAxis::Center => "center",
        ConstraintAxis::Max => "max",
        ConstraintAxis::Stretch => "stretch",
        ConstraintAxis::Scale => "scale",
    }
}

fn fmt_align(a: Align) -> &'static str {
    match a {
        Align::Start => "start",
        Align::Center => "center",
        Align::End => "end",
        Align::Stretch => "stretch",
        Align::Baseline => "baseline",
        Align::SpaceBetween => "between",
    }
}

fn fmt_justify(j: Justify) -> &'static str {
    match j {
        Justify::Start => "start",
        Justify::Center => "center",
        Justify::End => "end",
        Justify::SpaceBetween => "between",
        Justify::SpaceAround => "around",
        Justify::SpaceEvenly => "evenly",
    }
}

fn fmt_boolean_op(op: BooleanOp) -> &'static str {
    match op {
        BooleanOp::Union => "union",
        BooleanOp::Subtract => "subtract",
        BooleanOp::Intersect => "intersect",
        BooleanOp::Exclude => "exclude",
    }
}

fn fmt_image_scale_mode(m: ImageScaleMode) -> &'static str {
    match m {
        ImageScaleMode::Fill => "fill",
        ImageScaleMode::Fit => "fit",
        ImageScaleMode::Crop => "crop",
        ImageScaleMode::Tile => "tile",
    }
}

fn fmt_stroke_align(a: StrokeAlign) -> &'static str {
    match a {
        StrokeAlign::Inside => "inside",
        StrokeAlign::Center => "center",
        StrokeAlign::Outside => "outside",
    }
}

fn fmt_stroke_cap(c: StrokeCap) -> &'static str {
    match c {
        StrokeCap::None => "none",
        StrokeCap::Round => "round",
        StrokeCap::Square => "square",
        StrokeCap::LineArrow => "line-arrow",
        StrokeCap::TriangleArrow => "triangle-arrow",
    }
}

fn fmt_stroke_join(j: StrokeJoin) -> &'static str {
    match j {
        StrokeJoin::Miter => "miter",
        StrokeJoin::Bevel => "bevel",
        StrokeJoin::Round => "round",
    }
}

fn fmt_text_align(a: TextAlign) -> &'static str {
    match a {
        TextAlign::Left => "left",
        TextAlign::Center => "center",
        TextAlign::Right => "right",
        TextAlign::Justified => "justified",
    }
}

fn fmt_text_align_vertical(a: TextAlignVertical) -> &'static str {
    match a {
        TextAlignVertical::Top => "top",
        TextAlignVertical::Center => "center",
        TextAlignVertical::Bottom => "bottom",
    }
}

fn fmt_text_auto_resize(a: TextAutoResize) -> &'static str {
    match a {
        TextAutoResize::None => "none",
        TextAutoResize::WidthAndHeight => "width-and-height",
        TextAutoResize::Height => "height",
        TextAutoResize::Truncate => "truncate",
    }
}

fn fmt_text_case(c: TextCase) -> &'static str {
    match c {
        TextCase::Original => "original",
        TextCase::Upper => "upper",
        TextCase::Lower => "lower",
        TextCase::Title => "title",
        TextCase::SmallCaps => "small-caps",
        TextCase::SmallCapsForced => "small-caps-forced",
    }
}

fn fmt_text_decoration(d: TextDecoration) -> &'static str {
    match d {
        TextDecoration::None => "none",
        TextDecoration::Underline => "underline",
        TextDecoration::Strikethrough => "strikethrough",
    }
}

fn fmt_list_style(l: ListStyle) -> &'static str {
    match l {
        ListStyle::None => "none",
        ListStyle::Ordered => "ordered",
        ListStyle::Unordered => "unordered",
    }
}
