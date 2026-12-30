use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::ir::{
    AkDesignDocument, Align, AutoLayout, CornerRadii, DocumentColorProfile, GridTrack,
    INTERNAL_COMPONENTS_PAGE_ID, Justify, LayoutMode, ModuleKind, NodeId, NodeKind, NodeRecord,
    PageMeta, SizingMode, SlotDecl, SlotFill, SourceSpan, Transform2D, UseDecl, VectorData,
    normalize_f32,
};

use super::nodes::format_node;
use super::token_refs::write_color_attr;
use super::tokens_styles::{
    format_code_connect, format_collection, format_styles, format_theme_collection,
};
use super::{
    IMPLICIT_PAGE_ID, IMPLICIT_PAGE_NAME, escape_str, fmt_align, fmt_f32, fmt_justify,
    format_token_shorthand, push_indent, write_ident_or_string,
};

pub(super) struct FormatCtx<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) slots: &'a BTreeMap<NodeId, Vec<SlotDecl>>,
    pub(super) slot_fills: &'a BTreeMap<NodeId, Vec<SlotFill>>,
    /// Nodes whose slot children keep the form they have in the source.
    pub(super) as_written: &'a BTreeSet<NodeId>,
}

pub(super) fn format_inner(
    ctx: &FormatCtx<'_>,
    preservation_ref: Option<&str>,
    uses: &[UseDecl],
    spans: &BTreeMap<NodeId, SourceSpan>,
    kind: ModuleKind,
) -> String {
    let doc = ctx.doc;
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

    if !doc.pages.is_empty() {
        let (internal_pages, visible_pages): (Vec<&PageMeta>, Vec<&PageMeta>) = doc
            .pages
            .iter()
            .partition(|page| page.id.as_str() == INTERNAL_COMPONENTS_PAGE_ID);
        if let Some((last_page, leading_pages)) = visible_pages.split_last() {
            if had_section {
                out.push('\n');
            }
            let unwrap_last = is_implicit_default_page(last_page, spans)
                && (!leading_pages.is_empty() || kind != ModuleKind::Page);
            let page_blocks = if unwrap_last {
                leading_pages
            } else {
                visible_pages.as_slice()
            };
            for (idx, page) in page_blocks.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                format_page(&mut out, ctx, page, base_indent);
            }
            if unwrap_last {
                if !leading_pages.is_empty() {
                    out.push('\n');
                }
                for root_id in &last_page.root_children {
                    if let Some(node) = doc.nodes.get(root_id) {
                        format_node(&mut out, ctx, node, base_indent, None);
                    }
                }
            }
            had_section = true;
        }
        let internal_roots = internal_component_roots(doc, &internal_pages, &visible_pages);
        if !internal_roots.is_empty() {
            if had_section {
                out.push('\n');
            }
            push_indent(&mut out, base_indent);
            out.push_str("internal-components {\n");
            for node in internal_roots {
                format_node(&mut out, ctx, node, base_indent + 1, None);
            }
            push_indent(&mut out, base_indent);
            out.push_str("}\n");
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
                format_node(&mut out, ctx, node, base_indent, None);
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

fn internal_component_roots<'a>(
    doc: &'a AkDesignDocument,
    internal_pages: &[&'a PageMeta],
    visible_pages: &[&'a PageMeta],
) -> Vec<&'a NodeRecord> {
    let mut listed: BTreeSet<&'a NodeId> = BTreeSet::new();
    let mut roots: Vec<&'a NodeRecord> = Vec::new();
    for &page in internal_pages {
        for id in &page.root_children {
            if let Some(node) = doc.nodes.get(id)
                && listed.insert(id)
            {
                roots.push(node);
            }
        }
    }

    let mut unplaced: Vec<(&'a NodeId, &'a NodeRecord)> = doc
        .nodes
        .iter()
        .filter(|(id, node)| {
            matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet)
                && node
                    .parent
                    .as_ref()
                    .is_none_or(|parent| parent.as_str() == INTERNAL_COMPONENTS_PAGE_ID)
                && !listed.contains(id)
        })
        .collect();
    if unplaced.is_empty() {
        return roots;
    }

    let mut visible: BTreeSet<&'a NodeId> = BTreeSet::new();
    for &page in visible_pages {
        visible.extend(&page.root_children);
    }
    unplaced.retain(|(id, _)| !visible.contains(id));
    if unplaced.is_empty() {
        return roots;
    }

    let mut stack: Vec<&'a NodeId> = visible.iter().copied().collect();
    while let Some(id) = stack.pop() {
        if let Some(node) = doc.nodes.get(id) {
            for child in &node.children {
                if visible.insert(child) {
                    stack.push(child);
                }
            }
        }
    }
    unplaced.retain(|(id, _)| !visible.contains(id));
    unplaced
        .sort_by(|(a_id, a), (b_id, b)| a.order_key.cmp(&b.order_key).then_with(|| a_id.cmp(b_id)));
    roots.extend(unplaced.into_iter().map(|(_, node)| node));
    roots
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

fn is_implicit_default_page(page: &PageMeta, spans: &BTreeMap<NodeId, SourceSpan>) -> bool {
    let valid_id = if spans.is_empty() {
        page.id.as_str() == IMPLICIT_PAGE_ID
    } else {
        is_synthetic_default_page_id(page.id.as_str())
    };
    valid_id
        && page.name == IMPLICIT_PAGE_NAME
        && page.background.is_none()
        && page.background_token.is_none()
        && !page.root_children.is_empty()
        && !spans.contains_key(&page.id)
}

pub(super) fn format_page(out: &mut String, ctx: &FormatCtx<'_>, page: &PageMeta, indent: usize) {
    push_indent(out, indent);
    let _ = write!(
        out,
        "page \"{}\" id=\"{}\"",
        escape_str(&page.name),
        escape_str(page.id.as_str())
    );
    write_color_attr(out, "bg", page.background, page.background_token.as_deref());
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

pub(super) fn format_vector_attrs(out: &mut String, vec_data: &VectorData) {
    if vec_data.path_commands.is_empty()
        && vec_data.path_winding_rules.is_empty()
        && vec_data.stroke_path_commands.is_empty()
        && vec_data.baked_stroke_paths.is_empty()
        && vec_data.baked_stroke_windings.is_empty()
        && vec_data.winding_rule.is_none()
        && vec_data.network_blob_index.is_none()
        && vec_data.fill_geometry_blobs.is_empty()
        && vec_data.stroke_geometry_blobs.is_empty()
        && vec_data.outline.is_empty()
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
    if let [outline] = vec_data.outline.as_slice() {
        let _ = write!(out, " outline=\"{}\"", escape_str(outline));
    } else if !vec_data.outline.is_empty() {
        let quoted = vec_data.outline.iter();
        let quoted: Vec<_> = quoted
            .map(|path| format!("\"{}\"", escape_str(path)))
            .collect();
        let _ = write!(out, " outlines=[{}]", quoted.join(", "));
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

pub(super) fn format_transform_attrs(out: &mut String, t: Transform2D) {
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
        format_matrix(out, "transform", t);
    }
}

pub(super) fn format_matrix(out: &mut String, name: &str, t: Transform2D) {
    let [m00, m01, m02, m10, m11, m12] = [t.m00, t.m01, t.m02, t.m10, t.m11, t.m12].map(fmt_f32);
    let _ = write!(out, " {name}=[{m00}, {m01}, {m02}, {m10}, {m11}, {m12}]");
}

pub(super) fn format_size_attrs<'a>(
    out: &mut String,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
) {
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
            } else {
                format_token_shorthand(out, node, emitted_bindings, "w", "width");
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
            } else {
                format_token_shorthand(out, node, emitted_bindings, "h", "height");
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

    if normalize_f32(node.width) == 0.0
        && normalize_f32(node.height) == 0.0
        && !matches!(node.kind, NodeKind::Text | NodeKind::TextPath)
    {
        format_token_shorthand(out, node, emitted_bindings, "size", "size");
    }
}

pub(super) fn format_auto_layout_attrs<'a>(
    out: &mut String,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
) {
    let auto_layout = node.auto_layout.as_ref();
    let partial_override = node.kind == NodeKind::Instance
        && auto_layout.is_some_and(|al| {
            al.mode == LayoutMode::None
                && !node.explicit_layout.mode
                && (!node.explicit_layout.is_empty() || *al != AutoLayout::default())
        });
    if let Some(al) = auto_layout {
        format_layout_flow_attrs(out, al, !partial_override);
    }
    let gap = auto_layout.map_or(0.0, |al| al.gap);
    if normalize_f32(gap) != 0.0 || (partial_override && node.explicit_layout.gap) {
        let _ = write!(out, " gap={}", fmt_f32(gap));
    } else {
        format_token_shorthand(out, node, emitted_bindings, "gap", "gap");
    }
    if let Some(spacing) = auto_layout.and_then(|al| al.counter_axis_spacing) {
        let _ = write!(out, " row-gap={}", fmt_f32(spacing));
    } else {
        format_token_shorthand(
            out,
            node,
            emitted_bindings,
            "row-gap",
            "counter_axis_spacing",
        );
    }
    format_padding_attrs(out, node, emitted_bindings, partial_override);
    if let Some(al) = auto_layout {
        format_layout_flag_and_track_attrs(out, al);
    }
}

fn format_layout_flow_attrs(out: &mut String, al: &AutoLayout, emit_mode: bool) {
    if emit_mode {
        let mode_str = match al.mode {
            LayoutMode::None => "none",
            LayoutMode::Horizontal => "row",
            LayoutMode::Vertical => "column",
            LayoutMode::Grid => "grid",
        };
        let _ = write!(out, " layout={mode_str}");
    }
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
}

fn format_padding_attrs<'a>(
    out: &mut String,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
    partial_override: bool,
) {
    let p = node
        .auto_layout
        .as_ref()
        .map(|al| al.padding)
        .unwrap_or_default();
    let (t, r, b, l) = (
        normalize_f32(p.top),
        normalize_f32(p.right),
        normalize_f32(p.bottom),
        normalize_f32(p.left),
    );
    let exp = node.explicit_layout;
    if partial_override {
        let all_explicit =
            exp.padding_top && exp.padding_right && exp.padding_bottom && exp.padding_left;
        if all_explicit && t == r && r == b && b == l {
            let _ = write!(out, " p={}", fmt_f32(t));
        } else {
            for (attr, val, stated) in [
                ("pt", t, exp.padding_top),
                ("pr", r, exp.padding_right),
                ("pb", b, exp.padding_bottom),
                ("pl", l, exp.padding_left),
            ] {
                if stated || val != 0.0 {
                    let _ = write!(out, " {attr}={}", fmt_f32(val));
                }
            }
        }
    } else if t != 0.0 || r != 0.0 || b != 0.0 || l != 0.0 {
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
    let stated_top = partial_override && exp.padding_top;
    let stated_right = partial_override && exp.padding_right;
    let stated_bottom = partial_override && exp.padding_bottom;
    let stated_left = partial_override && exp.padding_left;
    for (attr, stored_key, is_zero) in [
        (
            "p",
            "padding",
            t == 0.0
                && r == 0.0
                && b == 0.0
                && l == 0.0
                && !stated_top
                && !stated_right
                && !stated_bottom
                && !stated_left,
        ),
        (
            "px",
            "padding_x",
            l == 0.0 && r == 0.0 && !stated_left && !stated_right,
        ),
        (
            "py",
            "padding_y",
            t == 0.0 && b == 0.0 && !stated_top && !stated_bottom,
        ),
        ("pt", "padding_top", t == 0.0 && !stated_top),
        ("pr", "padding_right", r == 0.0 && !stated_right),
        ("pb", "padding_bottom", b == 0.0 && !stated_bottom),
        ("pl", "padding_left", l == 0.0 && !stated_left),
    ] {
        if is_zero {
            format_token_shorthand(out, node, emitted_bindings, attr, stored_key);
        }
    }
}

fn format_layout_flag_and_track_attrs(out: &mut String, al: &AutoLayout) {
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

pub(super) fn format_radius_attrs<'a>(
    out: &mut String,
    node: &'a NodeRecord,
    emitted_bindings: &mut BTreeSet<&'a str>,
) {
    let r = node.corner_radii;
    let is_instance = node.kind == NodeKind::Instance;
    if is_instance && !node.states_corner_radii() {
        return;
    }
    let is_sharp = r == CornerRadii::default();
    let is_partial = is_instance && !node.stated_look.has_all_corners();
    let states_sharp = is_instance && node.states_literal_corner();
    if is_partial || (is_sharp && !states_sharp) {
        format_token_shorthand(out, node, emitted_bindings, "radius", "corner_radii");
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
