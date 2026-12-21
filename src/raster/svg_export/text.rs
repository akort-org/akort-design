use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, ColorRgba, NodeRecord, PaintKind, TextData, TextDecoration};
use crate::raster::tint_svg_current_color;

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

        let default_color = resolve_default_text_color(node, text);
        let default_hex = color_hex_rgb(default_color);
        let default_alpha = default_color.a.clamp(0.0, 1.0);

        let mut text_attrs = BTreeMap::new();
        text_attrs.insert("fill", default_hex.clone());
        if (default_alpha - 1.0).abs() > 1e-4 {
            text_attrs.insert("fill-opacity", fmt_f32(default_alpha));
        }
        text_attrs.insert("font-family", text.default_style.font.family.clone());
        text_attrs.insert("font-size", fmt_f32(text.default_style.font_size));
        text_attrs.insert("font-weight", text.default_style.font.weight.to_string());
        text_attrs.insert("xml:space", "preserve".to_owned());

        write_indent(out, depth)?;
        write_tag(out, "text", &text_attrs, false)?;
        if let Some(shaped) = shaped {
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
                let run_hex = color_hex_rgb(run_color);
                let run_alpha = run_color.a.clamp(0.0, 1.0);
                if run_hex != default_hex {
                    tspan_attrs.insert("fill", run_hex);
                }
                if (run_alpha - default_alpha).abs() > 1e-4 {
                    tspan_attrs.insert("fill-opacity", fmt_f32(run_alpha));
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
                write_tag(out, "tspan", &tspan_attrs, false)?;
                out.push_str(&escape_xml_text(&run.text))?;
                out.push_str("</tspan>")?;
            }
        } else {
            out.push_str(&escape_xml_text(&text.content))?;
        }
        out.push_str("</text>\n")?;
        Ok(())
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
        .rfind(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}
