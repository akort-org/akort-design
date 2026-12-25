use std::collections::BTreeMap;
use std::f32::consts::TAU;

use tiny_skia::FillRule;

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, CapabilityDiagnostic, GradientStop, ImageFilters, ImageScaleMode, NodeRecord, Paint,
    PaintKind, Transform2D,
};
use crate::layout::compose_transform2d;
use crate::raster::paint::undrawn::{TurnedImages, paint_approximations};
use crate::raster::paint::{
    close_angular_stops, sample_sorted_gradient_stops, sort_gradient_stops,
};
use crate::raster::resolve_fill_rule;

use super::SvgExportContext;
use super::paths::emit_geometry_element;
use super::xml_util::{
    BudgetedStringBuf, color_hex_rgb, emit_gradient_stops, fmt_f32, format_svg_transform2d,
    grad_extent_radius_for_rect, grad_point_to_node, grad_to_node_matrix,
    image_filters_are_identity, invert_transform2d, is_plain_unrounded_rect, write_indent,
    write_tag,
};

impl<'a> SvgExportContext<'a> {
    pub(super) fn register_paint_server(
        &mut self,
        paint: &Paint,
        w: f32,
        h: f32,
        node_id: &str,
    ) -> DesignResult<Option<(String, Option<f32>)>> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(None);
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
                Ok(Some((color_hex_rgb(*color), opt_a)))
            }
            PaintKind::GradientLinear {
                stops, transform, ..
            } => {
                let Some(id) = self.register_linear_gradient(stops, *transform, opacity, w, h)?
                else {
                    return Ok(None);
                };
                Ok(Some((format!("url(#{id})"), None)))
            }
            PaintKind::GradientRadial {
                stops, transform, ..
            } => {
                let Some(id) = self.register_radial_gradient(stops, *transform, opacity, w, h)?
                else {
                    return Ok(None);
                };
                Ok(Some((format!("url(#{id})"), None)))
            }
            PaintKind::Image {
                asset_hash,
                scale_mode: ImageScaleMode::Tile,
                scaling_factor,
                filters,
                ..
            } => {
                let Some(id) = self.register_tile_image_pattern(
                    asset_hash,
                    *scaling_factor,
                    *filters,
                    w,
                    h,
                    node_id,
                )?
                else {
                    return Ok(None);
                };
                let opt_a = if (opacity - 1.0).abs() > 1e-4 {
                    Some(opacity)
                } else {
                    None
                };
                Ok(Some((format!("url(#{id})"), opt_a)))
            }
            PaintKind::Pattern { .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: "pattern paint is unsupported during SVG export".to_owned(),
                });
                Ok(None)
            }
            PaintKind::Video { .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: "video paint is unsupported during SVG export".to_owned(),
                });
                Ok(None)
            }
            PaintKind::Custom { kind, .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: format!("custom paint `{kind}` is unsupported during SVG export"),
                });
                Ok(None)
            }
            PaintKind::GradientAngular { .. }
            | PaintKind::GradientDiamond { .. }
            | PaintKind::Image { .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: "paint kind is unsupported as a direct SVG stroke paint server"
                        .to_owned(),
                });
                Ok(None)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_image_fill(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        paint_rect: Option<(f32, f32, f32, f32)>,
        asset_hash: &str,
        scale_mode: ImageScaleMode,
        image_transform: Option<Transform2D>,
        scaling_factor: f32,
        filters: Option<ImageFilters>,
        opacity: f32,
        blend_mode: BlendMode,
        clip_to_node: bool,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if scale_mode == ImageScaleMode::Tile {
            if let Some(pat_id) = self.register_tile_image_pattern(
                asset_hash,
                scaling_factor,
                filters,
                w,
                h,
                node.id.as_str(),
            )? {
                let mut attrs = BTreeMap::new();
                attrs.insert("fill", format!("url(#{pat_id})"));
                if (opacity - 1.0).abs() > 1e-4 {
                    attrs.insert("fill-opacity", fmt_f32(opacity));
                }
                if let Some(css_blend) = self.blend_mode_to_css_with_diag(blend_mode, &node.id) {
                    attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                if let Some((rx, ry, rw, rh)) = paint_rect {
                    attrs.insert("height", fmt_f32(rh.max(0.0)));
                    attrs.insert("width", fmt_f32(rw.max(0.0)));
                    attrs.insert("x", fmt_f32(rx));
                    attrs.insert("y", fmt_f32(ry));
                    write_indent(out, depth)?;
                    write_tag(out, "rect", &attrs, true)?;
                    out.push('\n')?;
                } else {
                    let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                }
            }
            return Ok(());
        }

        let Some(img_ref) = self.register_embedded_image(asset_hash, node.id.as_str())? else {
            return Ok(());
        };
        if w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        let (iw, ih) = img_ref.dims.map_or((w.max(1.0), h.max(1.0)), |(a, b)| {
            (a.max(1) as f32, b.max(1) as f32)
        });
        let img_ts = match scale_mode {
            ImageScaleMode::Fill => {
                let s = (w / iw).max(h / ih);
                let tx = (w - iw * s) * 0.5;
                let ty = (h - ih * s) * 0.5;
                Transform2D {
                    m00: s,
                    m01: 0.0,
                    m02: tx,
                    m10: 0.0,
                    m11: s,
                    m12: ty,
                }
            }
            ImageScaleMode::Fit => {
                let s = (w / iw).min(h / ih);
                let tx = (w - iw * s) * 0.5;
                let ty = (h - ih * s) * 0.5;
                Transform2D {
                    m00: s,
                    m01: 0.0,
                    m02: tx,
                    m10: 0.0,
                    m11: s,
                    m12: ty,
                }
            }
            ImageScaleMode::Crop => {
                let base = image_transform
                    .and_then(invert_transform2d)
                    .unwrap_or_else(Transform2D::identity);
                let box_scale = Transform2D {
                    m00: w.max(1e-4),
                    m01: 0.0,
                    m02: 0.0,
                    m10: 0.0,
                    m11: h.max(1e-4),
                    m12: 0.0,
                };
                let inv_img = Transform2D {
                    m00: 1.0 / iw,
                    m01: 0.0,
                    m02: 0.0,
                    m10: 0.0,
                    m11: 1.0 / ih,
                    m12: 0.0,
                };
                compose_transform2d(compose_transform2d(box_scale, base), inv_img)
            }
            ImageScaleMode::Tile => unreachable!(),
        };

        let filter_id = match filters {
            Some(f) if !image_filters_are_identity(f) => {
                self.register_image_filters_def(f, node.id.as_str())?
            }
            _ => None,
        };

        let needs_clip = clip_to_node
            && (matches!(scale_mode, ImageScaleMode::Fill | ImageScaleMode::Crop)
                || !is_plain_unrounded_rect(node));
        let clip_id = if needs_clip {
            let Some(cid) = self.register_clip_path(node, w, h)? else {
                return Ok(());
            };
            Some(cid)
        } else {
            None
        };
        let css_blend = self.blend_mode_to_css_with_diag(blend_mode, &node.id);

        let mut use_attrs = BTreeMap::new();
        if let Some(fid) = filter_id {
            use_attrs.insert("filter", format!("url(#{fid})"));
        }
        use_attrs.insert("href", format!("#{}", img_ref.def_id));
        if let Some(ts_attr) = format_svg_transform2d(img_ts) {
            use_attrs.insert("transform", ts_attr);
        }

        if let Some(cid) = clip_id {
            let mut g_attrs = BTreeMap::new();
            g_attrs.insert("clip-path", format!("url(#{cid})"));
            if (opacity - 1.0).abs() > 1e-4 {
                g_attrs.insert("opacity", fmt_f32(opacity));
            }
            if let Some(cb) = css_blend {
                g_attrs.insert("style", format!("mix-blend-mode:{cb}"));
            }
            write_indent(out, depth)?;
            write_tag(out, "g", &g_attrs, false)?;
            out.push('\n')?;
            write_indent(out, depth + 1)?;
            write_tag(out, "use", &use_attrs, true)?;
            out.push('\n')?;
            write_indent(out, depth)?;
            out.push_str("</g>\n")?;
        } else {
            if (opacity - 1.0).abs() > 1e-4 {
                use_attrs.insert("opacity", fmt_f32(opacity));
            }
            if let Some(cb) = css_blend {
                use_attrs.insert("style", format!("mix-blend-mode:{cb}"));
            }
            write_indent(out, depth)?;
            write_tag(out, "use", &use_attrs, true)?;
            out.push('\n')?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_diamond_gradient(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        extent_rect: (f32, f32, f32, f32),
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        blend_mode: BlendMode,
        clip_to_node: bool,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if stops.is_empty() || w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        let clip_id = if clip_to_node {
            self.register_clip_path(node, w, h)?
        } else {
            None
        };
        let (a, b, c, d, e, f) = grad_to_node_matrix(transform, w, h);
        let matrix_str = format!(
            "matrix({} {} {} {} {} {})",
            fmt_f32(a),
            fmt_f32(b),
            fmt_f32(c),
            fmt_f32(d),
            fmt_f32(e),
            fmt_f32(f),
        );
        let r = grad_extent_radius_for_rect(transform, extent_rect, w, h);
        let quadrants = [
            (
                (0.75_f32, 0.75_f32),
                [
                    (0.5, 0.5),
                    (0.5 + r, 0.5),
                    (0.5 + r, 0.5 + r),
                    (0.5, 0.5 + r),
                ],
            ),
            (
                (0.25_f32, 0.75_f32),
                [
                    (0.5, 0.5),
                    (0.5, 0.5 + r),
                    (0.5 - r, 0.5 + r),
                    (0.5 - r, 0.5),
                ],
            ),
            (
                (0.25_f32, 0.25_f32),
                [
                    (0.5, 0.5),
                    (0.5 - r, 0.5),
                    (0.5 - r, 0.5 - r),
                    (0.5, 0.5 - r),
                ],
            ),
            (
                (0.75_f32, 0.25_f32),
                [
                    (0.5, 0.5),
                    (0.5, 0.5 - r),
                    (0.5 + r, 0.5 - r),
                    (0.5 + r, 0.5),
                ],
            ),
        ];

        let mut g_attrs = BTreeMap::new();
        if let Some(cid) = clip_id {
            g_attrs.insert("clip-path", format!("url(#{cid})"));
        }
        g_attrs.insert("data-gradient-kind", "diamond".to_owned());
        if let Some(css_blend) = self.blend_mode_to_css_with_diag(blend_mode, &node.id) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        write_indent(out, depth)?;
        write_tag(out, "g", &g_attrs, false)?;
        out.push('\n')?;

        for ((x2, y2), poly) in quadrants {
            let gid = self.alloc_id("grad");
            let mut lg_attrs = BTreeMap::new();
            lg_attrs.insert("gradientTransform", matrix_str.clone());
            lg_attrs.insert("gradientUnits", "userSpaceOnUse".to_owned());
            lg_attrs.insert("id", gid.clone());
            lg_attrs.insert("x1", "0.5".to_owned());
            lg_attrs.insert("x2", fmt_f32(x2));
            lg_attrs.insert("y1", "0.5".to_owned());
            lg_attrs.insert("y2", fmt_f32(y2));
            self.defs.push_str("    ")?;
            write_tag(&mut self.defs, "linearGradient", &lg_attrs, false)?;
            self.defs.push('\n')?;
            emit_gradient_stops(&mut self.defs, stops, opacity)?;
            self.defs.push_str("    </linearGradient>\n")?;

            let p0 = grad_point_to_node(transform, poly[0].0, poly[0].1, w, h);
            let p1 = grad_point_to_node(transform, poly[1].0, poly[1].1, w, h);
            let p2 = grad_point_to_node(transform, poly[2].0, poly[2].1, w, h);
            let p3 = grad_point_to_node(transform, poly[3].0, poly[3].1, w, h);
            let d_attr = format!(
                "M {} {} L {} {} L {} {} L {} {} Z",
                fmt_f32(p0.0),
                fmt_f32(p0.1),
                fmt_f32(p1.0),
                fmt_f32(p1.1),
                fmt_f32(p2.0),
                fmt_f32(p2.1),
                fmt_f32(p3.0),
                fmt_f32(p3.1),
            );
            let mut p_attrs = BTreeMap::new();
            p_attrs.insert("d", d_attr);
            p_attrs.insert("fill", format!("url(#{gid})"));
            write_indent(out, depth + 1)?;
            write_tag(out, "path", &p_attrs, true)?;
            out.push('\n')?;
        }

        write_indent(out, depth)?;
        out.push_str("</g>\n")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_angular_gradient(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        extent_rect: (f32, f32, f32, f32),
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        blend_mode: BlendMode,
        clip_to_node: bool,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if stops.is_empty() || w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        const SECTORS: usize = 64;
        let clip_id = if clip_to_node {
            self.register_clip_path(node, w, h)?
        } else {
            None
        };
        let mut sorted = sort_gradient_stops(stops);
        close_angular_stops(&mut sorted);
        let r = grad_extent_radius_for_rect(transform, extent_rect, w, h);
        let (cx, cy) = grad_point_to_node(transform, 0.5, 0.5, w, h);

        let mut g_attrs = BTreeMap::new();
        if let Some(cid) = clip_id {
            g_attrs.insert("clip-path", format!("url(#{cid})"));
        }
        g_attrs.insert("data-gradient-kind", "angular".to_owned());
        if let Some(css_blend) = self.blend_mode_to_css_with_diag(blend_mode, &node.id) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        write_indent(out, depth)?;
        write_tag(out, "g", &g_attrs, false)?;
        out.push('\n')?;

        for i in 0..SECTORS {
            let a0 = TAU * (i as f32 / SECTORS as f32);
            let a1 = TAU * ((i + 1) as f32 / SECTORS as f32) + 0.002;
            let mid_t = (i as f32 + 0.5) / SECTORS as f32;
            let col = sample_sorted_gradient_stops(&sorted, mid_t, opacity);
            let (x0, y0) =
                grad_point_to_node(transform, 0.5 + r * a0.cos(), 0.5 + r * a0.sin(), w, h);
            let (x1, y1) =
                grad_point_to_node(transform, 0.5 + r * a1.cos(), 0.5 + r * a1.sin(), w, h);
            let d_attr = format!(
                "M {} {} L {} {} L {} {} Z",
                fmt_f32(cx),
                fmt_f32(cy),
                fmt_f32(x0),
                fmt_f32(y0),
                fmt_f32(x1),
                fmt_f32(y1),
            );
            let mut p_attrs = BTreeMap::new();
            p_attrs.insert("d", d_attr);
            p_attrs.insert("fill", color_hex_rgb(col));
            let alpha = col.a.clamp(0.0, 1.0);
            if (alpha - 1.0).abs() > 1e-4 {
                p_attrs.insert("fill-opacity", fmt_f32(alpha));
            }
            write_indent(out, depth + 1)?;
            write_tag(out, "path", &p_attrs, true)?;
            out.push('\n')?;
        }

        write_indent(out, depth)?;
        out.push_str("</g>\n")?;
        Ok(())
    }

    pub(super) fn report_approximation(&mut self, paint: &Paint, node_id: &str) {
        for missing in paint_approximations(paint, node_id, TurnedImages::Svg) {
            self.extend_diagnostics_dedup(&[missing], None);
        }
    }

    pub(super) fn emit_single_fill(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        fill: &Paint,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if !fill.visible || fill.opacity <= 0.0 {
            return Ok(());
        }
        self.report_approximation(fill, node.id.as_str());
        let opacity = fill.opacity.clamp(0.0, 1.0);
        match &fill.kind {
            PaintKind::GradientAngular {
                stops, transform, ..
            } => self.emit_angular_gradient(
                node,
                w,
                h,
                (0.0, 0.0, w, h),
                stops,
                *transform,
                opacity,
                fill.blend_mode,
                true,
                out,
                depth,
            ),
            PaintKind::GradientDiamond {
                stops, transform, ..
            } => self.emit_diamond_gradient(
                node,
                w,
                h,
                (0.0, 0.0, w, h),
                stops,
                *transform,
                opacity,
                fill.blend_mode,
                true,
                out,
                depth,
            ),
            PaintKind::Image {
                asset_hash,
                scale_mode,
                image_transform,
                scaling_factor,
                filters,
                ..
            } => self.emit_image_fill(
                node,
                w,
                h,
                None,
                asset_hash,
                *scale_mode,
                *image_transform,
                *scaling_factor,
                *filters,
                opacity,
                fill.blend_mode,
                true,
                out,
                depth,
            ),
            PaintKind::Video { poster_hash, .. } => {
                let message = if poster_hash.is_some() {
                    "video paint rendered via static poster fallback"
                } else {
                    "video paint has no decodable poster; skipped"
                };
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message: message.to_owned(),
                });
                if let Some(hash) = poster_hash {
                    self.emit_image_fill(
                        node,
                        w,
                        h,
                        None,
                        hash,
                        ImageScaleMode::Fill,
                        None,
                        1.0,
                        None,
                        opacity,
                        fill.blend_mode,
                        true,
                        out,
                        depth,
                    )?;
                }
                Ok(())
            }
            _ => {
                if let Some((paint_val, fill_opacity)) =
                    self.register_paint_server(fill, w, h, node.id.as_str())?
                {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("fill", paint_val);
                    if let Some(op) = fill_opacity {
                        attrs.insert("fill-opacity", fmt_f32(op));
                    }
                    if resolve_fill_rule(node) == FillRule::EvenOdd {
                        attrs.insert("fill-rule", "evenodd".to_owned());
                    }
                    if let Some(css_blend) =
                        self.blend_mode_to_css_with_diag(fill.blend_mode, &node.id)
                    {
                        attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                    }
                    let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                }
                Ok(())
            }
        }
    }
}
