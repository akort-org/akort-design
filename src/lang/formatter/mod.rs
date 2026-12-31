mod attrs;
mod comments;
mod documentation;
mod export_presets;
mod guides;
mod module;
mod nodes;
mod paint_order;
mod slots;
mod stroke_looks;
pub(crate) mod token_refs;
mod tokens_styles;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, Align, BlendMode, BooleanOp, ColorRgba, ConstraintAxis, ImageScaleMode,
    Justify, LineList, ListStyle, MaskKind, ModuleKind, NodeId, NodeKind, NodeRecord, ParsedModule,
    SourceId, StrokeAlign, StrokeCap, StrokeJoin, TextAlign, TextAlignVertical, TextAutoResize,
    TextCase, TextDecoration, is_valid_source_id, normalize_f32,
};
use crate::traits::DesignFormatter;

pub(crate) use comments::{Formatted, MovedNodes, MovedTexts, format_checked, print_moved};
use module::FormatCtx;
pub(crate) use module::is_synthetic_default_page_id;

pub(crate) const MISSING_ID_PREFIX: &str = "__missing_";
pub(crate) const IMPLICIT_PAGE_ID: &str = "page.default";
pub(crate) const IMPLICIT_PAGE_NAME: &str = "Page 1";

/// Deterministic `.akd` source formatter and missing-ID assigner implementing [`DesignFormatter`].
#[derive(Debug, Default, Clone, Copy)]
pub struct AkDesignFormatter;

impl AkDesignFormatter {
    /// Creates a new [`AkDesignFormatter`].
    pub fn new() -> Self {
        Self
    }
}

impl DesignFormatter for AkDesignFormatter {
    fn format(&self, doc: &AkDesignDocument) -> String {
        let ctx = FormatCtx {
            doc,
            slots: &BTreeMap::new(),
            slot_fills: &BTreeMap::new(),
            as_written: &BTreeSet::new(),
        };
        module::format_inner(&ctx, None, &[], &BTreeMap::new(), ModuleKind::SingleFile)
    }

    fn format_module(&self, module: &ParsedModule) -> DesignResult<String> {
        Ok(print_module(module, &BTreeSet::new()))
    }

    fn assign_missing_ids(&self, doc: &mut AkDesignDocument) {
        let _ = assign_missing_ids_with_map(doc);
    }
}

/// Prints `module`; the nodes `as_written` keep their slot children in the form of the source.
fn print_module(module: &ParsedModule, as_written: &BTreeSet<NodeId>) -> String {
    let ctx = FormatCtx {
        doc: &module.document,
        slots: &module.slots,
        slot_fills: &module.slot_fills,
        as_written,
    };
    let preservation_ref = module.preservation_ref.as_deref();
    let (uses, spans) = (&module.uses, &module.spans);
    module::format_inner(&ctx, preservation_ref, uses, spans, module.kind)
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
        for target in node.link_nodes_mut() {
            if let Some(mapped) = remap.get(target) {
                target.clone_from(mapped);
            }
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

pub(crate) fn node_kind_slug(kind: NodeKind) -> &'static str {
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
        NodeKind::Slice => "slice",
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

pub(crate) fn format_color(c: ColorRgba) -> String {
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

pub(crate) fn fmt_f32(v: f32) -> String {
    let v = normalize_f32(v);
    format!("{v}")
}

pub(crate) fn escape_str(s: &str) -> String {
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

fn format_token_shorthand<'a>(
    out: &mut String,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
    attr: &str,
    stored_key: &'static str,
) {
    if let Some(tok) = node.variable_bindings.fields.get(stored_key)
        && is_valid_ref_name(tok)
    {
        let _ = write!(out, " {attr}=${tok}");
        emitted_bindings.insert(stored_key);
    }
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
        StrokeCap::TriangleFilled => "triangle-filled",
        StrokeCap::Diamond => "diamond",
        StrokeCap::Circle => "circle",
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
        TextAutoResize::TruncateHeight => "height-truncate",
        TextAutoResize::TruncateWidthAndHeight => "width-and-height-truncate",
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

/// The value of `list` for a text of `lines` lines: one word if all are alike.
fn fmt_list(list: &[LineList], lines: usize) -> String {
    let word = |line: &LineList| {
        let word = match line.style {
            ListStyle::None => "none",
            ListStyle::Ordered => "ordered",
            ListStyle::Unordered => "unordered",
        };
        if *line == LineList::new(line.style) {
            word.to_owned()
        } else {
            format!("{word} {}", line.level)
        }
    };
    match &list[..list.len().min(lines)] {
        [] => "none".to_owned(),
        [line] if *line == LineList::new(line.style) => word(line),
        lines => format!(
            "[{}]",
            lines.iter().map(word).collect::<Vec<_>>().join(", ")
        ),
    }
}
