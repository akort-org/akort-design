use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CapabilityDiagnostic, ColorRgba, DecorationStyle, ImageScaleMode, NodeRecord, Paint, PaintKind,
    ShapedGlyphRun, TextData, TextDecoration, TextStyle,
};
use crate::raster::display_list::record_text::snap_baseline;
use crate::raster::{
    TextPaintPlan, first_solid_fill_color, plan_text_paint, run_own_color, run_style_for_cluster,
    text_paint_diagnostics, tint_svg_current_color,
};

use super::SvgExportContext;
use super::xml_util::{
    BudgetedStringBuf, color_hex_rgb, escape_xml_text, fmt_f32, write_indent, write_tag,
};

impl<'a> SvgExportContext<'a> {
    pub(super) fn emit_text(
        &mut self,
        node: &NodeRecord,
        text: &TextData,
        w: f32,
        h: f32,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let shaped = match self.shaper.shape_text(
            text,
            (w > 0.0).then_some(w),
            (h > 0.0).then_some(h),
        ) {
            Ok(s) => {
                self.extend_diagnostics_dedup(&s.diagnostics, Some(node.id.as_str()));
                Some(s)
            }
            Err(DesignError::UnsupportedFeature(reason)) => {
                self.push_diagnostic_dedup(CapabilityDiagnostic {
                        code: "SvgTextShapingFallback".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: format!(
                            "SVG text shaping unavailable ({reason}); falling back to unshaped text content"
                        ),
                    });
                None
            }
            Err(err) => return Err(err),
        };
        if shaped.as_ref().is_some_and(|s| s.runs.is_empty()) {
            return Ok(());
        }

        let (doc, resolved) = (self.doc, self.resolved);
        for diag in text_paint_diagnostics(doc, resolved, node) {
            self.push_diagnostic_dedup(diag);
        }

        let content = match &shaped {
            Some(shaped) => TextContent::Spans(
                shaped
                    .runs
                    .iter()
                    .map(|run| {
                        let run_style = run
                            .glyphs
                            .first()
                            .and_then(|g| run_style_for_cluster(text, g.cluster as usize));
                        TextSpan {
                            attrs: span_attrs(run, run_style.unwrap_or(&text.default_style)),
                            own_color: run_own_color(doc, resolved, text, run_style),
                            text: &run.text,
                        }
                    })
                    .collect(),
            ),
            None => TextContent::Raw(&text.content),
        };
        let mut attrs = BTreeMap::new();
        attrs.insert("font-family", text.default_style.font.family.clone());
        attrs.insert("font-size", fmt_f32(text.default_style.font_size));
        attrs.insert("font-weight", text.default_style.font.weight.to_string());
        attrs.insert("xml:space", "preserve".to_owned());
        let element = TextElement { attrs, content };

        // Spans with their own colour are painted once, by the first plain layer.
        let mut own_spans_pending = element.has_own_spans();
        match plan_text_paint(doc, resolved, node) {
            TextPaintPlan::Hidden => {}
            TextPaintPlan::Solid(color) => {
                let fill = LayerFill::solid(color);
                element.write(&fill, OwnSpans::Paint, None, out, depth)?;
                own_spans_pending = false;
            }
            TextPaintPlan::Layers(layers) => {
                let metrics = shaped.as_ref().map(|s| (s.metrics.width, s.metrics.height));
                let (text_w, text_h) = metrics.unwrap_or((w, h));
                let pad = text.default_style.font_size.max(0.0);
                let extent = (
                    -pad,
                    -pad,
                    w.max(text_w) + 2.0 * pad,
                    h.max(text_h) + 2.0 * pad,
                );
                for paint in layers {
                    if needs_text_clip(&paint.kind) {
                        self.emit_clipped_text_layer(
                            node, &element, paint, w, h, extent, out, depth,
                        )?;
                        continue;
                    }
                    let Some((value, alpha)) =
                        self.register_paint_server(paint, w, h, node.id.as_str())?
                    else {
                        continue;
                    };
                    let fill = LayerFill {
                        value,
                        alpha: alpha.unwrap_or(1.0),
                    };
                    let own = if own_spans_pending {
                        OwnSpans::Paint
                    } else {
                        OwnSpans::Hide
                    };
                    let blend = self.blend_mode_to_css_with_diag(paint.blend_mode, &node.id);
                    element.write(&fill, own, blend, out, depth)?;
                    own_spans_pending = false;
                }
            }
        }
        if own_spans_pending {
            element.write(&LayerFill::none(), OwnSpans::Paint, None, out, depth)?;
        }
        Ok(())
    }

    /// Paints a fill with no SVG paint-server equivalent through a clip made of the glyphs.
    #[allow(clippy::too_many_arguments)]
    fn emit_clipped_text_layer(
        &mut self,
        node: &NodeRecord,
        element: &TextElement<'_>,
        paint: &Paint,
        w: f32,
        h: f32,
        extent: (f32, f32, f32, f32),
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let clip_id = self.alloc_id("clip");
        let mut clip_attrs = BTreeMap::new();
        clip_attrs.insert("id", clip_id.clone());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "clipPath", &clip_attrs, false)?;
        self.defs.push('\n')?;
        let opaque = LayerFill::solid(ColorRgba::default());
        element.write(&opaque, OwnSpans::Omit, None, &mut self.defs, 3)?;
        self.defs.push_str("    </clipPath>\n")?;

        let mut group_attrs = BTreeMap::new();
        group_attrs.insert("clip-path", format!("url(#{clip_id})"));
        write_indent(out, depth)?;
        write_tag(out, "g", &group_attrs, false)?;
        out.push('\n')?;
        self.emit_paint_in_rect(node, extent, w, h, paint, out, depth + 1)?;
        write_indent(out, depth)?;
        out.push_str("</g>\n")
    }

    pub(super) fn emit_icon(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let name = match node.icon_name.as_deref() {
            Some(n) if !n.is_empty() => n,
            _ => {
                self.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "UnknownIconName".to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message: "icon node has no icon_name".to_owned(),
                });
                return Ok(());
            }
        };
        let Some(raw_svg) = self.icons.resolve_svg(name) else {
            self.push_diagnostic_dedup(CapabilityDiagnostic {
                code: "UnknownIconName".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: format!("unknown icon `{name}`"),
            });
            return Ok(());
        };
        if raw_svg.trim().is_empty() {
            self.push_diagnostic_dedup(CapabilityDiagnostic {
                code: "IconRenderFallback".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: format!("icon `{name}` resolved to empty SVG markup"),
            });
            return Ok(());
        }
        if w <= 0.0 || h <= 0.0 {
            self.push_diagnostic_dedup(CapabilityDiagnostic {
                code: "IconRenderFallback".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: format!("icon `{name}` has non-positive bounds ({w}x{h})"),
            });
        }
        let tint = first_solid_fill_color(node).unwrap_or_default();
        let tinted = tint_svg_current_color(raw_svg, tint);
        let mut attrs = BTreeMap::new();
        attrs.insert("data-icon", name.to_owned());
        attrs.insert(
            "transform",
            format!("scale({} {})", fmt_f32(w / 24.0), fmt_f32(h / 24.0)),
        );
        write_indent(out, depth)?;
        write_tag(out, "g", &attrs, false)?;
        out.push_str(tinted.trim())?;
        out.push_str("</g>\n")?;
        Ok(())
    }
}

/// How a layer treats spans that carry their own colour.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnSpans {
    Paint,
    Hide,
    /// Leaves them out; a clip path ignores `fill="none"`.
    Omit,
}

struct LayerFill {
    value: String,
    alpha: f32,
}

impl LayerFill {
    fn solid(color: ColorRgba) -> Self {
        Self {
            value: color_hex_rgb(color),
            alpha: color.a.clamp(0.0, 1.0),
        }
    }

    fn none() -> Self {
        Self {
            value: "none".to_owned(),
            alpha: 1.0,
        }
    }
}

struct TextSpan<'t> {
    attrs: BTreeMap<&'static str, String>,
    own_color: Option<ColorRgba>,
    text: &'t str,
}

enum TextContent<'t> {
    Spans(Vec<TextSpan<'t>>),
    /// Unshaped source text; span colours are not applied.
    Raw(&'t str),
}

struct TextElement<'t> {
    attrs: BTreeMap<&'static str, String>,
    content: TextContent<'t>,
}

impl TextElement<'_> {
    fn has_own_spans(&self) -> bool {
        match &self.content {
            TextContent::Spans(spans) => spans.iter().any(|span| span.own_color.is_some()),
            TextContent::Raw(_) => false,
        }
    }

    fn write(
        &self,
        fill: &LayerFill,
        own_spans: OwnSpans,
        blend: Option<&str>,
        out: &mut BudgetedStringBuf<'_>,
        depth: usize,
    ) -> DesignResult<()> {
        let mut attrs = self.attrs.clone();
        attrs.insert("fill", fill.value.clone());
        if (fill.alpha - 1.0).abs() > 1e-4 {
            attrs.insert("fill-opacity", fmt_f32(fill.alpha));
        }
        if let Some(blend) = blend {
            attrs.insert("style", format!("mix-blend-mode:{blend}"));
        }
        write_indent(out, depth)?;
        write_tag(out, "text", &attrs, false)?;
        match &self.content {
            TextContent::Raw(content) => out.push_str(&escape_xml_text(content))?,
            TextContent::Spans(spans) => {
                for span in spans {
                    let mut attrs = span.attrs.clone();
                    match (span.own_color, own_spans) {
                        (Some(_), OwnSpans::Omit) => continue,
                        (Some(_), OwnSpans::Hide) => {
                            attrs.insert("fill", "none".to_owned());
                        }
                        (Some(color), OwnSpans::Paint) => {
                            let own = LayerFill::solid(color);
                            if (own.alpha - fill.alpha).abs() > 1e-4 {
                                attrs.insert("fill-opacity", fmt_f32(own.alpha));
                            }
                            if own.value != fill.value {
                                attrs.insert("fill", own.value);
                            }
                        }
                        (None, _) => {}
                    }
                    write_tag(out, "tspan", &attrs, false)?;
                    out.push_str(&escape_xml_text(span.text))?;
                    out.push_str("</tspan>")?;
                }
            }
        }
        out.push_str("</text>\n")
    }
}

fn span_attrs(run: &ShapedGlyphRun, style: &TextStyle) -> BTreeMap<&'static str, String> {
    let mut attrs = BTreeMap::new();
    attrs.insert("font-family", run.font_family.clone());
    attrs.insert("font-size", fmt_f32(run.font_size));
    attrs.insert("font-weight", run.font_weight.to_string());
    if run.font_italic {
        attrs.insert("font-style", "italic".to_owned());
    }
    match style.decoration {
        TextDecoration::Underline => {
            attrs.insert("text-decoration", "underline".to_owned());
        }
        TextDecoration::Strikethrough => {
            attrs.insert("text-decoration", "line-through".to_owned());
        }
        TextDecoration::None => {}
    }
    if style.decoration != TextDecoration::None {
        let look = style.decoration_look;
        match look.style {
            DecorationStyle::Solid => {}
            DecorationStyle::Dotted => {
                attrs.insert("text-decoration-style", "dotted".to_owned());
            }
            DecorationStyle::Wavy => {
                attrs.insert("text-decoration-style", "wavy".to_owned());
            }
        }
        for (key, length) in [
            ("text-decoration-thickness", look.thickness),
            ("text-underline-offset", look.offset),
        ] {
            if let Some(length) = length {
                let pixels = fmt_f32(length.in_pixels(run.font_size));
                attrs.insert(key, format!("{pixels}px"));
            }
        }
        if let Some(color) = look.color {
            attrs.insert("text-decoration-color", color_hex_rgb(color));
        }
    }
    attrs.insert("x", fmt_f32(run.x));
    attrs.insert("y", fmt_f32(snap_baseline(run.line_y)));
    attrs
}

/// Mirrors the kinds `emit_filled_path_with_paint` draws through a clip instead of a paint server.
fn needs_text_clip(kind: &PaintKind) -> bool {
    match kind {
        PaintKind::GradientAngular { .. } | PaintKind::GradientDiamond { .. } => true,
        PaintKind::Image { scale_mode, .. } => *scale_mode != ImageScaleMode::Tile,
        PaintKind::Video { poster_hash, .. } => poster_hash.is_some(),
        PaintKind::Solid { .. }
        | PaintKind::GradientLinear { .. }
        | PaintKind::GradientRadial { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Custom { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use crate::ir::wire_render_only::RetainedMessageBuilder;
    use crate::ir::{
        AkDesignDocument, ColorRgba, NodeId, NodeKind, NodeRecord, PreservedFigData, ResolvedView,
        TextData, TextRun, WireGuid,
    };
    use crate::limits::RequestMemoryBudget;
    use crate::raster::export_svg;
    use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

    fn exported(stored: bool, run_color: Option<ColorRgba>) -> String {
        let mut text = TextData {
            content: "Hi".to_owned(),
            ..TextData::default()
        };
        text.default_style.font.family = "Inter".to_owned();
        if run_color.is_some() {
            let mut style = text.default_style.clone();
            style.color = run_color;
            text.runs = vec![TextRun {
                start: 0,
                end: 2,
                style,
            }];
        }
        let id = NodeId::new("label");
        let node = NodeRecord {
            id: id.clone(),
            kind: NodeKind::Text,
            width: 80.0,
            height: 24.0,
            wire_guid: Some(WireGuid::new(1, 2)),
            text: Some(text),
            ..NodeRecord::default()
        };
        let mut doc = AkDesignDocument::default();
        doc.nodes.insert(id.clone(), node);
        if stored {
            let budget = RequestMemoryBudget::default();
            let builder = RetainedMessageBuilder::new(&budget).unwrap();
            let mut preserved = PreservedFigData::default();
            preserved.wire_store.render_only = Some(builder.finish().unwrap().message);
            doc.preserved = Some(preserved.into());
        }
        let shaper = CosmicTextShaper::new();
        let resolved = ResolvedView::default();
        export_svg(&doc, &id, &resolved, &shaper, &LucideIconResolver).unwrap()
    }

    #[test]
    fn a_stored_text_without_a_fill_exports_only_spans_with_their_own_colour() {
        let authored = exported(false, None);
        assert!(authored.contains("fill=\"#000000\""), "{authored}");

        let stored = exported(true, None);
        assert!(!stored.contains("<text"), "{stored}");

        let red = exported(true, Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)));
        assert!(red.contains("fill=\"#ff0000\""), "{red}");
        assert!(!red.contains("#000000"), "{red}");
    }
}
