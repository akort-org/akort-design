use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, EffectKind, GradientStop, MaskKind, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView, Stroke, StrokeCap, StrokeJoin,
    TextData, TextDecoration, Transform2D,
};
use crate::raster::{
    build_node_path, path_to_svg_d, resolve_child_occurrences, resolve_occurrence_box,
    resolve_occurrence_node, tint_svg_current_color,
};
use crate::traits::{IconResolver, TextShaper};

pub fn export_svg(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    resolved: &ResolvedView,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
) -> DesignResult<String> {
    if let Some(page) = doc.pages.iter().find(|p| &p.id == node_id) {
        return export_page_svg(doc, page, resolved, shaper, icons);
    }

    let root_occ = OccurrenceId::new(node_id.as_str());
    let root_node = resolve_occurrence_node(doc, resolved, &root_occ, node_id)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
    let (origin_x, origin_y, w, h) = resolve_occurrence_box(resolved, &root_occ, root_node, None);
    let width = w.max(1.0);
    let height = h.max(1.0);

    let mut ctx = SvgExportContext {
        doc,
        resolved,
        shaper,
        icons,
        defs: Vec::new(),
        next_id: 1,
    };
    let mut body = String::new();
    ctx.emit_occurrence(&root_occ, node_id, (origin_x, origin_y), true, &mut body, 1)?;

    Ok(assemble_svg_document(width, height, &ctx.defs, &body))
}

fn export_page_svg(
    doc: &AkDesignDocument,
    page: &crate::ir::PageMeta,
    resolved: &ResolvedView,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
) -> DesignResult<String> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for child_id in &page.root_children {
        let occ = OccurrenceId::new(child_id.as_str());
        if let Some(node) = resolve_occurrence_node(doc, resolved, &occ, child_id)
            && node.visible
        {
            let (x, y, w, h) = resolve_occurrence_box(resolved, &occ, node, None);
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
        }
    }
    let (origin_x, origin_y, width, height) = if min_x.is_finite() && max_x > min_x && max_y > min_y
    {
        (
            min_x,
            min_y,
            (max_x - min_x).max(1.0),
            (max_y - min_y).max(1.0),
        )
    } else {
        (0.0, 0.0, 1.0, 1.0)
    };

    let mut ctx = SvgExportContext {
        doc,
        resolved,
        shaper,
        icons,
        defs: Vec::new(),
        next_id: 1,
    };
    let mut body = String::new();
    if let Some(bg) = page.background {
        let mut attrs = BTreeMap::new();
        attrs.insert("fill", color_hex_rgb(bg));
        if bg.a < 1.0 {
            attrs.insert("fill-opacity", fmt_f32(bg.a));
        }
        attrs.insert("height", fmt_f32(height));
        attrs.insert("width", fmt_f32(width));
        attrs.insert("x", "0".to_owned());
        attrs.insert("y", "0".to_owned());
        write_indent(&mut body, 1);
        write_tag(&mut body, "rect", &attrs, true);
        body.push('\n');
    }

    for child_id in &page.root_children {
        let occ = OccurrenceId::new(child_id.as_str());
        ctx.emit_occurrence(&occ, child_id, (origin_x, origin_y), false, &mut body, 1)?;
    }

    Ok(assemble_svg_document(width, height, &ctx.defs, &body))
}

fn assemble_svg_document(width: f32, height: f32, defs: &[String], body: &str) -> String {
    let mut out = String::new();
    let mut root_attrs = BTreeMap::new();
    root_attrs.insert("height", fmt_f32(height));
    root_attrs.insert(
        "viewBox",
        format!("0 0 {} {}", fmt_f32(width), fmt_f32(height)),
    );
    root_attrs.insert("width", fmt_f32(width));
    root_attrs.insert("xmlns", "http://www.w3.org/2000/svg".to_owned());
    write_tag(&mut out, "svg", &root_attrs, false);
    out.push('\n');

    if !defs.is_empty() {
        out.push_str("  <defs>\n");
        for def in defs {
            out.push_str(def);
        }
        out.push_str("  </defs>\n");
    }

    out.push_str(body);
    out.push_str("</svg>\n");
    out
}

struct SvgExportContext<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
    defs: Vec<String>,
    next_id: usize,
}

impl<'a> SvgExportContext<'a> {
    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    fn emit_occurrence(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_origin: (f32, f32),
        is_root: bool,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        let Some(node) = resolve_occurrence_node(self.doc, self.resolved, occ_id, source_id) else {
            return Ok(());
        };
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }

        let (abs_x, abs_y, w, h) =
            resolve_occurrence_box(self.resolved, occ_id, node, Some(parent_origin));
        let local_x = if is_root {
            0.0
        } else {
            abs_x - parent_origin.0
        };
        let local_y = if is_root {
            0.0
        } else {
            abs_y - parent_origin.1
        };

        let filter_id = self.register_effects_filter(node);
        let transform_attr = build_svg_node_transform(local_x, local_y, w, h, node);

        let mut g_attrs = BTreeMap::new();
        g_attrs.insert("data-node-id", node.id.as_str().to_owned());
        if !node.name.is_empty() {
            g_attrs.insert("data-name", node.name.clone());
        }
        if let Some(ts) = transform_attr {
            g_attrs.insert("transform", ts);
        }
        if (node.opacity - 1.0).abs() > 1e-4 {
            g_attrs.insert("opacity", fmt_f32(node.opacity.clamp(0.0, 1.0)));
        }
        if let Some(css_blend) = blend_mode_to_css(node.blend_mode) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        if let Some(fid) = filter_id {
            g_attrs.insert("filter", format!("url(#{fid})"));
        }

        write_indent(out, depth);
        write_tag(out, "g", &g_attrs, false);
        out.push('\n');

        match node.kind {
            NodeKind::Text | NodeKind::TextPath => {
                if let Some(text) = &node.text {
                    self.emit_text(node, text, w, h, out, depth + 1)?;
                }
            }
            NodeKind::Icon => {
                self.emit_icon(node, w, h, out, depth + 1);
            }
            _ => {
                self.emit_shape_fills_and_strokes(node, w, h, out, depth + 1);
            }
        }

        let children = resolve_child_occurrences(self.doc, self.resolved, occ_id, node);
        if !children.is_empty() {
            let mut ordered: Vec<(OccurrenceId, NodeId)> = children;
            if node
                .auto_layout
                .as_ref()
                .is_some_and(|al| al.reverse_z_index)
            {
                ordered.reverse();
            }

            let clip_id = if node.clips_content {
                self.register_clip_path(node, w, h)
            } else {
                None
            };

            let child_depth = if let Some(cid) = &clip_id {
                let mut clip_attrs = BTreeMap::new();
                clip_attrs.insert("clip-path", format!("url(#{cid})"));
                write_indent(out, depth + 1);
                write_tag(out, "g", &clip_attrs, false);
                out.push('\n');
                depth + 2
            } else {
                depth + 1
            };

            self.emit_children_with_masks(&ordered, (abs_x, abs_y), out, child_depth)?;

            if clip_id.is_some() {
                write_indent(out, depth + 1);
                out.push_str("</g>\n");
            }
        }

        write_indent(out, depth);
        out.push_str("</g>\n");
        Ok(())
    }

    fn emit_children_with_masks(
        &mut self,
        ordered: &[(OccurrenceId, NodeId)],
        parent_origin: (f32, f32),
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        let mut active_mask = false;
        for (child_occ, child_source) in ordered {
            let Some(child_node) =
                resolve_occurrence_node(self.doc, self.resolved, child_occ, child_source)
            else {
                continue;
            };
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            if child_node.is_mask {
                if active_mask {
                    write_indent(out, depth);
                    out.push_str("</g>\n");
                }
                let mask_id = self.register_sibling_mask(child_occ, child_node, parent_origin);
                let mut mask_attrs = BTreeMap::new();
                mask_attrs.insert("mask", format!("url(#{mask_id})"));
                write_indent(out, depth);
                write_tag(out, "g", &mask_attrs, false);
                out.push('\n');
                active_mask = true;
                continue;
            }
            let cur_depth = if active_mask { depth + 1 } else { depth };
            self.emit_occurrence(
                child_occ,
                child_source,
                parent_origin,
                false,
                out,
                cur_depth,
            )?;
        }
        if active_mask {
            write_indent(out, depth);
            out.push_str("</g>\n");
        }
        Ok(())
    }

    fn register_sibling_mask(
        &mut self,
        mask_occ: &OccurrenceId,
        mask_node: &NodeRecord,
        parent_origin: (f32, f32),
    ) -> String {
        let id = self.alloc_id("mask");
        let (ax, ay, w, h) =
            resolve_occurrence_box(self.resolved, mask_occ, mask_node, Some(parent_origin));
        let lx = ax - parent_origin.0;
        let ly = ay - parent_origin.1;
        let mask_type = match mask_node.mask_kind.unwrap_or(MaskKind::Alpha) {
            MaskKind::Luminance => "luminance",
            MaskKind::Alpha | MaskKind::Vector => "alpha",
        };
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        attrs.insert("style", format!("mask-type:{mask_type}"));
        def.push_str("    ");
        write_tag(&mut def, "mask", &attrs, false);
        def.push('\n');

        let mut shape_attrs = BTreeMap::new();
        shape_attrs.insert("fill", "#ffffff".to_owned());
        if let Some(ts) = build_svg_node_transform(lx, ly, w, h, mask_node) {
            shape_attrs.insert("transform", ts);
        }
        emit_geometry_element(mask_node, w, h, shape_attrs, &mut def, 3);
        def.push_str("    </mask>\n");
        self.defs.push(def);
        id
    }

    fn register_clip_path(&mut self, node: &NodeRecord, w: f32, h: f32) -> Option<String> {
        let id = self.alloc_id("clip");
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        def.push_str("    ");
        write_tag(&mut def, "clipPath", &attrs, false);
        def.push('\n');
        emit_geometry_element(node, w, h, BTreeMap::new(), &mut def, 3);
        def.push_str("    </clipPath>\n");
        self.defs.push(def);
        Some(id)
    }

    fn register_effects_filter(&mut self, node: &NodeRecord) -> Option<String> {
        let mut primitives = String::new();
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            match &effect.kind {
                EffectKind::DropShadow {
                    color,
                    offset_x,
                    offset_y,
                    radius,
                    ..
                } => {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("dx", fmt_f32(*offset_x));
                    attrs.insert("dy", fmt_f32(*offset_y));
                    attrs.insert("flood-color", color_hex_rgb(*color));
                    attrs.insert("flood-opacity", fmt_f32(color.a.clamp(0.0, 1.0)));
                    attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
                    primitives.push_str("      ");
                    write_tag(&mut primitives, "feDropShadow", &attrs, true);
                    primitives.push('\n');
                }
                EffectKind::LayerBlur { radius } => {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
                    primitives.push_str("      ");
                    write_tag(&mut primitives, "feGaussianBlur", &attrs, true);
                    primitives.push('\n');
                }
                EffectKind::InnerShadow { .. }
                | EffectKind::BackgroundBlur { .. }
                | EffectKind::Exotic { .. } => {}
            }
        }
        if primitives.is_empty() {
            return None;
        }
        let id = self.alloc_id("filter");
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        def.push_str("    ");
        write_tag(&mut def, "filter", &attrs, false);
        def.push('\n');
        def.push_str(&primitives);
        def.push_str("    </filter>\n");
        self.defs.push(def);
        Some(id)
    }

    fn register_paint_server(&mut self, paint: &Paint) -> Option<(String, Option<f32>)> {
        if !paint.visible || paint.opacity <= 0.0 {
            return None;
        }
        let opacity = paint.opacity.clamp(0.0, 1.0);
        match &paint.kind {
            PaintKind::Solid { color, .. } => {
                let eff_a = (color.a * opacity).clamp(0.0, 1.0);
                let opt_a = if (eff_a - 1.0).abs() > 1e-4 {
                    Some(eff_a)
                } else {
                    None
                };
                Some((color_hex_rgb(*color), opt_a))
            }
            PaintKind::GradientLinear { stops, transform } => {
                let id = self.register_linear_gradient(stops, *transform, opacity)?;
                Some((format!("url(#{id})"), None))
            }
            PaintKind::GradientRadial { stops, transform }
            | PaintKind::GradientAngular { stops, transform }
            | PaintKind::GradientDiamond { stops, transform } => {
                let id = self.register_radial_gradient(stops, *transform, opacity)?;
                Some((format!("url(#{id})"), None))
            }
            PaintKind::Image { .. }
            | PaintKind::Pattern { .. }
            | PaintKind::Video { .. }
            | PaintKind::Custom { .. } => None,
        }
    }

    fn register_linear_gradient(
        &mut self,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
    ) -> Option<String> {
        if stops.is_empty() {
            return None;
        }
        let id = self.alloc_id("grad");
        let (x1, y1, x2, y2) = linear_gradient_endpoints(transform);
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        attrs.insert("x1", fmt_f32(x1));
        attrs.insert("x2", fmt_f32(x2));
        attrs.insert("y1", fmt_f32(y1));
        attrs.insert("y2", fmt_f32(y2));
        def.push_str("    ");
        write_tag(&mut def, "linearGradient", &attrs, false);
        def.push('\n');
        emit_gradient_stops(&mut def, stops, opacity);
        def.push_str("    </linearGradient>\n");
        self.defs.push(def);
        Some(id)
    }

    fn register_radial_gradient(
        &mut self,
        stops: &[GradientStop],
        _transform: Transform2D,
        opacity: f32,
    ) -> Option<String> {
        if stops.is_empty() {
            return None;
        }
        let id = self.alloc_id("grad");
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("cx", "0.5".to_owned());
        attrs.insert("cy", "0.5".to_owned());
        attrs.insert("id", id.clone());
        attrs.insert("r", "0.5".to_owned());
        def.push_str("    ");
        write_tag(&mut def, "radialGradient", &attrs, false);
        def.push('\n');
        emit_gradient_stops(&mut def, stops, opacity);
        def.push_str("    </radialGradient>\n");
        self.defs.push(def);
        Some(id)
    }

    fn emit_shape_fills_and_strokes(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        out: &mut String,
        depth: usize,
    ) {
        for fill in &node.fills {
            if let Some((paint_val, fill_opacity)) = self.register_paint_server(fill) {
                let mut attrs = BTreeMap::new();
                attrs.insert("fill", paint_val);
                if let Some(op) = fill_opacity {
                    attrs.insert("fill-opacity", fmt_f32(op));
                }
                if let Some(rule) = node.vector.as_ref().and_then(|v| v.winding_rule.as_deref())
                    && rule.eq_ignore_ascii_case("evenodd")
                {
                    attrs.insert("fill-rule", "evenodd".to_owned());
                }
                if let Some(css_blend) = blend_mode_to_css(fill.blend_mode) {
                    attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                emit_geometry_element(node, w, h, attrs, out, depth);
            }
        }

        for stroke in &node.strokes {
            if stroke.weight <= 0.0 {
                continue;
            }
            if let Some((paint_val, stroke_opacity)) = self.register_paint_server(&stroke.paint) {
                let mut attrs = BTreeMap::new();
                attrs.insert("fill", "none".to_owned());
                attrs.insert("stroke", paint_val);
                if let Some(op) = stroke_opacity {
                    attrs.insert("stroke-opacity", fmt_f32(op));
                }
                apply_stroke_attrs(&mut attrs, stroke);
                emit_geometry_element(node, w, h, attrs, out, depth);
            }
        }
    }

    fn emit_text(
        &mut self,
        node: &NodeRecord,
        text: &TextData,
        w: f32,
        h: f32,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        let shaped =
            self.shaper
                .shape_text(text, (w > 0.0).then_some(w), (h > 0.0).then_some(h))?;
        let default_color = resolve_default_text_color(node, text);

        let mut text_attrs = BTreeMap::new();
        text_attrs.insert("fill", color_hex_rgb(default_color));
        if (default_color.a - 1.0).abs() > 1e-4 {
            text_attrs.insert("fill-opacity", fmt_f32(default_color.a));
        }
        text_attrs.insert("font-family", text.default_style.font.family.clone());
        text_attrs.insert("font-size", fmt_f32(text.default_style.font_size));
        text_attrs.insert("font-weight", text.default_style.font.weight.to_string());
        text_attrs.insert("xml:space", "preserve".to_owned());

        write_indent(out, depth);
        write_tag(out, "text", &text_attrs, false);
        if shaped.runs.is_empty() {
            out.push_str(&escape_xml_text(&text.content));
        } else {
            for run in &shaped.runs {
                let mut tspan_attrs = BTreeMap::new();
                tspan_attrs.insert("font-family", run.font_family.clone());
                tspan_attrs.insert("font-size", fmt_f32(run.font_size));
                tspan_attrs.insert("font-weight", run.font_weight.to_string());
                if run.font_italic {
                    tspan_attrs.insert("font-style", "italic".to_owned());
                }
                let run_color = run
                    .glyphs
                    .first()
                    .and_then(|g| run_style_for_cluster(text, g.cluster as usize))
                    .and_then(|s| s.color)
                    .unwrap_or(default_color);
                if run_color != default_color {
                    tspan_attrs.insert("fill", color_hex_rgb(run_color));
                }
                let deco = run
                    .glyphs
                    .first()
                    .and_then(|g| run_style_for_cluster(text, g.cluster as usize))
                    .map_or(text.default_style.decoration, |s| s.decoration);
                match deco {
                    TextDecoration::Underline => {
                        tspan_attrs.insert("text-decoration", "underline".to_owned());
                    }
                    TextDecoration::Strikethrough => {
                        tspan_attrs.insert("text-decoration", "line-through".to_owned());
                    }
                    TextDecoration::None => {}
                }
                tspan_attrs.insert("x", fmt_f32(run.x));
                tspan_attrs.insert("y", fmt_f32(run.line_y));
                write_tag(out, "tspan", &tspan_attrs, false);
                out.push_str(&escape_xml_text(&run.text));
                out.push_str("</tspan>");
            }
        }
        out.push_str("</text>\n");
        Ok(())
    }

    fn emit_icon(&self, node: &NodeRecord, w: f32, h: f32, out: &mut String, depth: usize) {
        let Some(name) = node.icon_name.as_deref() else {
            return;
        };
        let Some(raw_svg) = self.icons.resolve_svg(name) else {
            return;
        };
        let tint = first_solid_fill_color(node).unwrap_or_default();
        let tinted = tint_svg_current_color(raw_svg, tint);
        let mut attrs = BTreeMap::new();
        attrs.insert("data-icon", name.to_owned());
        attrs.insert(
            "transform",
            format!("scale({} {})", fmt_f32(w / 24.0), fmt_f32(h / 24.0)),
        );
        write_indent(out, depth);
        write_tag(out, "g", &attrs, false);
        out.push_str(tinted.trim());
        out.push_str("</g>\n");
    }
}

fn emit_geometry_element(
    node: &NodeRecord,
    w: f32,
    h: f32,
    mut attrs: BTreeMap<&str, String>,
    out: &mut String,
    depth: usize,
) {
    match node.kind {
        NodeKind::Line => {
            attrs.insert("x1", "0".to_owned());
            attrs.insert("x2", fmt_f32(w));
            attrs.insert("y1", "0".to_owned());
            attrs.insert("y2", fmt_f32(h));
            write_indent(out, depth);
            write_tag(out, "line", &attrs, true);
            out.push('\n');
        }
        NodeKind::Ellipse if node.ellipse_arc.is_none() => {
            attrs.insert("cx", fmt_f32(w * 0.5));
            attrs.insert("cy", fmt_f32(h * 0.5));
            attrs.insert("rx", fmt_f32(w * 0.5));
            attrs.insert("ry", fmt_f32(h * 0.5));
            write_indent(out, depth);
            write_tag(out, "ellipse", &attrs, true);
            out.push('\n');
        }
        NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Frame
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Section
        | NodeKind::Image
            if node.corner_smoothing <= 0.0
                && (node.corner_radii.top_left - node.corner_radii.top_right).abs() < 1e-4
                && (node.corner_radii.top_left - node.corner_radii.bottom_right).abs() < 1e-4
                && (node.corner_radii.top_left - node.corner_radii.bottom_left).abs() < 1e-4 =>
        {
            attrs.insert("height", fmt_f32(h));
            if node.corner_radii.top_left > 0.0 {
                let r = node.corner_radii.top_left.min(w * 0.5).min(h * 0.5);
                attrs.insert("rx", fmt_f32(r));
                attrs.insert("ry", fmt_f32(r));
            }
            attrs.insert("width", fmt_f32(w));
            attrs.insert("x", "0".to_owned());
            attrs.insert("y", "0".to_owned());
            write_indent(out, depth);
            write_tag(out, "rect", &attrs, true);
            out.push('\n');
        }
        _ => {
            if let Some(path) = build_node_path(node, w, h) {
                let d = path_to_svg_d(&path);
                if !d.is_empty() {
                    attrs.insert("d", d);
                    write_indent(out, depth);
                    write_tag(out, "path", &attrs, true);
                    out.push('\n');
                }
            }
        }
    }
}

fn emit_gradient_stops(out: &mut String, stops: &[GradientStop], opacity: f32) {
    let mut sorted: Vec<&GradientStop> = stops.iter().collect();
    sorted.sort_by(|a, b| a.position.total_cmp(&b.position));
    for stop in sorted {
        let mut s_attrs = BTreeMap::new();
        s_attrs.insert("offset", fmt_f32(stop.position.clamp(0.0, 1.0)));
        s_attrs.insert("stop-color", color_hex_rgb(stop.color));
        let eff_a = (stop.color.a * opacity).clamp(0.0, 1.0);
        if (eff_a - 1.0).abs() > 1e-4 {
            s_attrs.insert("stop-opacity", fmt_f32(eff_a));
        }
        out.push_str("      ");
        write_tag(out, "stop", &s_attrs, true);
        out.push('\n');
    }
}

fn linear_gradient_endpoints(t: Transform2D) -> (f32, f32, f32, f32) {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if det.abs() <= 1e-6 {
        return (0.0, 0.5, 1.0, 0.5);
    }
    let inv_det = 1.0 / det;
    let map_inv = |gx: f32, gy: f32| -> (f32, f32) {
        let dx = gx - t.m02;
        let dy = gy - t.m12;
        (
            (t.m11 * dx - t.m01 * dy) * inv_det,
            (-t.m10 * dx + t.m00 * dy) * inv_det,
        )
    };
    let (x1, y1) = map_inv(0.0, 0.5);
    let (x2, y2) = map_inv(1.0, 0.5);
    (x1, y1, x2, y2)
}

fn apply_stroke_attrs(attrs: &mut BTreeMap<&str, String>, stroke: &Stroke) {
    attrs.insert("stroke-width", fmt_f32(stroke.weight));
    match stroke.cap {
        StrokeCap::Round => {
            attrs.insert("stroke-linecap", "round".to_owned());
        }
        StrokeCap::Square => {
            attrs.insert("stroke-linecap", "square".to_owned());
        }
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => {}
    }
    match stroke.join {
        StrokeJoin::Bevel => {
            attrs.insert("stroke-linejoin", "bevel".to_owned());
        }
        StrokeJoin::Round => {
            attrs.insert("stroke-linejoin", "round".to_owned());
        }
        StrokeJoin::Miter => {
            if (stroke.miter_limit - 4.0).abs() > 1e-4 {
                attrs.insert("stroke-miterlimit", fmt_f32(stroke.miter_limit));
            }
        }
    }
    if !stroke.dash_pattern.is_empty() {
        let list: Vec<String> = stroke.dash_pattern.iter().map(|v| fmt_f32(*v)).collect();
        attrs.insert("stroke-dasharray", list.join(" "));
    }
}

fn build_svg_node_transform(
    local_x: f32,
    local_y: f32,
    w: f32,
    h: f32,
    node: &NodeRecord,
) -> Option<String> {
    let mut parts = Vec::new();
    if local_x.abs() > 1e-4 || local_y.abs() > 1e-4 {
        parts.push(format!(
            "translate({} {})",
            fmt_f32(local_x),
            fmt_f32(local_y)
        ));
    }
    if node.rotation.abs() > 1e-4 {
        parts.push(format!(
            "rotate({} {} {})",
            fmt_f32(node.rotation),
            fmt_f32(w * 0.5),
            fmt_f32(h * 0.5)
        ));
    }
    if node.flip_x || node.flip_y {
        let sx = if node.flip_x { -1.0 } else { 1.0 };
        let sy = if node.flip_y { -1.0 } else { 1.0 };
        let tx = if node.flip_x { w } else { 0.0 };
        let ty = if node.flip_y { h } else { 0.0 };
        parts.push(format!(
            "translate({} {}) scale({} {})",
            fmt_f32(tx),
            fmt_f32(ty),
            fmt_f32(sx),
            fmt_f32(sy)
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn blend_mode_to_css(mode: BlendMode) -> Option<&'static str> {
    match mode {
        BlendMode::PassThrough | BlendMode::Normal => None,
        BlendMode::Darken => Some("darken"),
        BlendMode::Multiply => Some("multiply"),
        BlendMode::LinearBurn | BlendMode::ColorBurn => Some("color-burn"),
        BlendMode::Lighten => Some("lighten"),
        BlendMode::Screen => Some("screen"),
        BlendMode::LinearDodge | BlendMode::ColorDodge => Some("color-dodge"),
        BlendMode::Overlay => Some("overlay"),
        BlendMode::SoftLight => Some("soft-light"),
        BlendMode::HardLight => Some("hard-light"),
        BlendMode::Difference => Some("difference"),
        BlendMode::Exclusion => Some("exclusion"),
        BlendMode::Hue => Some("hue"),
        BlendMode::Saturation => Some("saturation"),
        BlendMode::Color => Some("color"),
        BlendMode::Luminosity => Some("luminosity"),
    }
}

fn first_solid_fill_color(node: &NodeRecord) -> Option<ColorRgba> {
    for fill in &node.fills {
        if !fill.visible {
            continue;
        }
        if let PaintKind::Solid { color, .. } = fill.kind {
            let mut c = color;
            c.a = (c.a * fill.opacity).clamp(0.0, 1.0);
            return Some(c);
        }
    }
    None
}

fn resolve_default_text_color(node: &NodeRecord, text: &TextData) -> ColorRgba {
    text.default_style
        .color
        .or_else(|| first_solid_fill_color(node))
        .unwrap_or_default()
}

fn run_style_for_cluster(text: &TextData, cluster: usize) -> Option<&crate::ir::TextStyle> {
    text.runs
        .iter()
        .find(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}

fn color_hex_rgb(color: ColorRgba) -> String {
    let to_u8 = |c: f32| -> u8 { (c.clamp(0.0, 1.0) * 255.0).round() as u8 };
    format!(
        "#{:02x}{:02x}{:02x}",
        to_u8(color.r),
        to_u8(color.g),
        to_u8(color.b)
    )
}

fn write_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_tag(out: &mut String, tag: &str, attrs: &BTreeMap<&str, String>, self_close: bool) {
    out.push('<');
    out.push_str(tag);
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&escape_xml_attr(v));
        out.push('"');
    }
    if self_close {
        out.push_str("/>");
    } else {
        out.push('>');
    }
}

fn escape_xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn fmt_f32(v: f32) -> String {
    let v = if !v.is_finite() || v == 0.0 { 0.0 } else { v };
    let rounded = (v * 10_000.0).round() / 10_000.0;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    let mut s = String::new();
    let _ = write!(&mut s, "{rounded:.4}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_owned() } else { s }
}
