use std::collections::BTreeMap;

use tiny_skia::{FillRule, Path};

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, CapabilityDiagnostic, ImageScaleMode, NodeKind, NodeRecord, Paint, PaintKind,
    Stroke, StrokeAlign, StrokeJoin, StrokeLook,
};
use crate::raster::display_list::PathFillRule;
use crate::raster::display_list::record_strokes::{all_subpaths_closed, per_side_stroke};
use crate::raster::geometry::{
    is_thin_shape, path_to_svg_d, thin_shape_stroke, vector_scale_transform,
};
use crate::raster::paint::{
    CapShape, StrokeLookResult, active_wave_wiggle, build_arrow_caps_path_budgeted, dashes_of,
    line_between_heads, node_has_active_wavering, stroke_look_outline, wave_stroke_reach,
};
use crate::raster::vector_outline::{
    StrokeGeometry, mixes_caps_or_joins, path_text, resolve_node_stroke_geometry, straddling,
    stroke_with_vertex_styles,
};
use crate::raster::{build_node_path, resolve_fill_rule};

use super::SvgExportContext;
use super::paths::{emit_geometry_element, emit_thin_stroke, path_has_closed_subpath};
use super::xml_util::{
    BudgetedStringBuf, apply_stroke_attrs, emit_masked_rect, fmt_f32, write_indent, write_tag,
};

/// The outline of `node`, or its `dashes`.
fn emit_stroked_geometry(
    node: &NodeRecord,
    w: f32,
    h: f32,
    dashes: Option<&Path>,
    mut attrs: BTreeMap<&str, String>,
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
) -> DesignResult<()> {
    let Some(dashes) = dashes else {
        return emit_geometry_element(node, w, h, attrs, out, depth).map(drop);
    };
    attrs.insert("d", path_to_svg_d(dashes));
    write_indent(out, depth)?;
    write_tag(out, "path", &attrs, true)?;
    out.push('\n')
}

impl<'a> SvgExportContext<'a> {
    fn register_outside_stroke_mask(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        stroke: &Stroke,
        cached_path: Option<&Path>,
    ) -> DesignResult<Option<String>> {
        let mut min_x = 0.0_f32;
        let mut min_y = 0.0_f32;
        let mut max_x = w.max(0.0);
        let mut max_y = h.max(0.0);
        if let Some(path) = cached_path {
            let b = path.bounds();
            if b.left().is_finite()
                && b.top().is_finite()
                && b.right().is_finite()
                && b.bottom().is_finite()
            {
                min_x = min_x.min(b.left());
                min_y = min_y.min(b.top());
                max_x = max_x.max(b.right());
                max_y = max_y.max(b.bottom());
            }
        }
        let width_scale = node
            .stroke_look
            .as_deref()
            .map_or(1.0, StrokeLook::max_width_scale);
        let wave_wiggle = active_wave_wiggle(node.stroke_look.as_deref());
        let pad = stroke_outer_pad(stroke, width_scale, wave_wiggle)
            .max((stroke.weight * width_scale).ceil() + 2.0)
            + 2.0;
        let mx = min_x - pad;
        let my = min_y - pad;
        let mw = (max_x - min_x + 2.0 * pad).max(1.0);
        let mh = (max_y - min_y + 2.0 * pad).max(1.0);

        let mut knockout = BudgetedStringBuf::new(self.budget)?;
        let mut shape_attrs = BTreeMap::new();
        shape_attrs.insert("fill", "#000000".to_owned());
        if resolve_fill_rule(node) == FillRule::EvenOdd {
            shape_attrs.insert("fill-rule", "evenodd".to_owned());
        }
        if !emit_geometry_element(node, w, h, shape_attrs, &mut knockout, 3)? {
            return Ok(None);
        }

        let mask_id = self.alloc_id("stroke-out-mask");
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(mh));
        m_attrs.insert("id", mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(mw));
        m_attrs.insert("x", fmt_f32(mx));
        m_attrs.insert("y", fmt_f32(my));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &m_attrs, false)?;
        self.defs.push('\n')?;

        let mut bg_attrs = BTreeMap::new();
        bg_attrs.insert("fill", "#ffffff".to_owned());
        bg_attrs.insert("height", fmt_f32(mh));
        bg_attrs.insert("width", fmt_f32(mw));
        bg_attrs.insert("x", fmt_f32(mx));
        bg_attrs.insert("y", fmt_f32(my));
        write_indent(&mut self.defs, 3)?;
        write_tag(&mut self.defs, "rect", &bg_attrs, true)?;
        self.defs.push('\n')?;

        self.defs.push_str(knockout.as_str())?;
        self.defs.push_str("    </mask>\n")?;
        Ok(Some(mask_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_paint_in_rect(
        &mut self,
        node: &NodeRecord,
        rect: (f32, f32, f32, f32),
        paint_w: f32,
        paint_h: f32,
        paint: &Paint,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(());
        }
        self.report_approximation(paint, node.id.as_str());
        let opacity = paint.opacity.clamp(0.0, 1.0);
        let (rx, ry, rw, rh) = rect;
        match &paint.kind {
            PaintKind::GradientAngular {
                stops, transform, ..
            } => self.emit_angular_gradient(
                node,
                paint_w,
                paint_h,
                rect,
                stops,
                *transform,
                opacity,
                paint.blend_mode,
                false,
                out,
                depth,
            ),
            PaintKind::GradientDiamond {
                stops, transform, ..
            } => self.emit_diamond_gradient(
                node,
                paint_w,
                paint_h,
                rect,
                stops,
                *transform,
                opacity,
                paint.blend_mode,
                false,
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
                paint_w,
                paint_h,
                Some(rect),
                asset_hash,
                *scale_mode,
                *image_transform,
                *scaling_factor,
                *filters,
                opacity,
                paint.blend_mode,
                false,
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
                        paint_w,
                        paint_h,
                        Some(rect),
                        hash,
                        ImageScaleMode::Fill,
                        None,
                        1.0,
                        None,
                        opacity,
                        paint.blend_mode,
                        false,
                        out,
                        depth,
                    )?;
                }
                Ok(())
            }
            _ => {
                if let Some((paint_val, fill_opacity)) =
                    self.register_paint_server(paint, paint_w, paint_h, node.id.as_str())?
                {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("fill", paint_val);
                    if let Some(op) = fill_opacity {
                        attrs.insert("fill-opacity", fmt_f32(op));
                    }
                    attrs.insert("height", fmt_f32(rh.max(0.0)));
                    if let Some(css_blend) =
                        self.blend_mode_to_css_with_diag(paint.blend_mode, &node.id)
                    {
                        attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                    }
                    attrs.insert("width", fmt_f32(rw.max(0.0)));
                    attrs.insert("x", fmt_f32(rx));
                    attrs.insert("y", fmt_f32(ry));
                    write_indent(out, depth)?;
                    write_tag(out, "rect", &attrs, true)?;
                    out.push('\n')?;
                }
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_filled_path_with_paint(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        extent_rect: (f32, f32, f32, f32),
        path_d: &str,
        is_evenodd: bool,
        paint: &Paint,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(());
        }
        match &paint.kind {
            PaintKind::GradientAngular { .. }
            | PaintKind::GradientDiamond { .. }
            | PaintKind::Image {
                scale_mode: ImageScaleMode::Fill | ImageScaleMode::Fit | ImageScaleMode::Crop,
                ..
            }
            | PaintKind::Video {
                poster_hash: Some(_),
                ..
            } => {
                let clip_id = self.register_path_clip(path_d, is_evenodd)?;
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("clip-path", format!("url(#{clip_id})"));
                write_indent(out, depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
                self.emit_paint_in_rect(node, extent_rect, w, h, paint, out, depth + 1)?;
                write_indent(out, depth)?;
                out.push_str("</g>\n")?;
                Ok(())
            }
            _ => {
                if let Some((paint_val, fill_opacity)) =
                    self.register_paint_server(paint, w, h, node.id.as_str())?
                {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("d", path_d.to_owned());
                    attrs.insert("fill", paint_val);
                    if let Some(op) = fill_opacity {
                        attrs.insert("fill-opacity", fmt_f32(op));
                    }
                    if is_evenodd {
                        attrs.insert("fill-rule", "evenodd".to_owned());
                    }
                    if let Some(css_blend) =
                        self.blend_mode_to_css_with_diag(paint.blend_mode, &node.id)
                    {
                        attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                    }
                    write_indent(out, depth)?;
                    write_tag(out, "path", &attrs, true)?;
                    out.push('\n')?;
                }
                Ok(())
            }
        }
    }

    pub(super) fn emit_shape_fills_and_strokes(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if matches!(node.kind, NodeKind::Polygon | NodeKind::Star) {
            let _ = build_node_path(node, w, h)?;
        }

        // Gradient fills are drawn unclipped if the shape has no path, so a thin arc must not reach them.
        let is_thin_arc = node.kind == NodeKind::Ellipse && is_thin_shape(node);
        for fill in node.fills.iter().filter(|_| !is_thin_arc) {
            self.emit_single_fill(node, w, h, fill, out, depth)?;
        }

        if node.kind == NodeKind::Image
            && node.fills.is_empty()
            && let Some(asset_hash) = &node.image_asset
        {
            self.emit_image_fill(
                node,
                w,
                h,
                None,
                asset_hash,
                ImageScaleMode::Fill,
                None,
                1.0,
                None,
                1.0,
                BlendMode::Normal,
                true,
                out,
                depth,
            )?;
        }

        self.emit_shape_strokes(node, w, h, out, depth)
    }

    pub(super) fn emit_shape_strokes(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let cached_path = if node.kind == NodeKind::Vector {
            build_node_path(node, w, h)?
        } else {
            None
        };

        let is_thin = is_thin_shape(node);
        for stroke in &node.strokes {
            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                continue;
            }

            if let Some(sides) = per_side_stroke(node, stroke, [w, h], self.budget)? {
                if node
                    .stroke_look
                    .as_deref()
                    .is_some_and(StrokeLook::has_variable_width)
                {
                    self.report(
                        "StrokeLookNotDrawn",
                        "the changing width of this stroke is ignored with per-side weights; it is an even line"
                            .to_owned(),
                        node,
                    );
                }
                if node_has_active_wavering(node) {
                    self.report(
                        "StrokeLookNotDrawn",
                        "the wavering of this stroke is ignored with per-side weights; it is an even line"
                            .to_owned(),
                        node,
                    );
                }
                if let Some(sides) = sides {
                    if let Some(problem) = sides.problem {
                        let message =
                            format!("the strokes of the sides are approximated: {problem}");
                        self.report("RoundedStrokeApproximation", message, node);
                    }
                    let bounds = sides.path.bounds();
                    self.emit_filled_path_with_paint(
                        node,
                        w,
                        h,
                        (bounds.left(), bounds.top(), bounds.width(), bounds.height()),
                        &path_to_svg_d(&sides.path),
                        sides.fill_rule == PathFillRule::EvenOdd,
                        &stroke.paint,
                        out,
                        depth,
                    )?;
                }
                continue;
            }

            if stroke.weight <= 0.0 {
                continue;
            }
            let thin = thin_shape_stroke(node, w, h, stroke);
            if is_thin && thin.is_none() {
                continue;
            }

            let Some((paint_val, stroke_opacity)) =
                self.register_paint_server(&stroke.paint, w, h, node.id.as_str())?
            else {
                continue;
            };
            let css_blend = self.blend_mode_to_css_with_diag(stroke.paint.blend_mode, &node.id);

            let is_open_only = node.kind == NodeKind::Vector
                && cached_path
                    .as_ref()
                    .is_none_or(|p| !path_has_closed_subpath(p));
            let effective_align = if is_open_only {
                StrokeAlign::Center
            } else {
                stroke.align
            };

            let mut attrs = BTreeMap::new();
            attrs.insert("fill", "none".to_owned());
            attrs.insert("stroke", paint_val.clone());
            if let Some(op) = stroke_opacity {
                attrs.insert("stroke-opacity", fmt_f32(op));
            }
            if let Some(cb) = css_blend {
                attrs.insert("style", format!("mix-blend-mode:{cb}"));
            }

            let mixed = node.vector.as_ref().filter(|data| {
                data.baked_stroke_paths.is_empty() && mixes_caps_or_joins(data, stroke)
            });
            if let Some(data) = mixed {
                if node
                    .stroke_look
                    .as_deref()
                    .is_some_and(StrokeLook::has_variable_width)
                {
                    self.report(
                        "StrokeLookNotDrawn",
                        "the changing width of this stroke is ignored with per-vertex caps or joins; it is an even line"
                            .to_owned(),
                        node,
                    );
                }
                if node_has_active_wavering(node) {
                    self.report(
                        "StrokeLookNotDrawn",
                        "the wavering of this stroke is ignored with per-vertex caps or joins; it is an even line"
                            .to_owned(),
                        node,
                    );
                }
                let is_closed = cached_path.as_ref().is_some_and(all_subpaths_closed);
                let wide = straddling(stroke, is_closed);
                let resize = vector_scale_transform(node, w, h);
                let area = stroke_with_vertex_styles(node, data, &wide, resize, self.budget)?;
                attrs.remove("stroke");
                attrs.insert("fill", paint_val.clone());
                if let Some(opacity) = attrs.remove("stroke-opacity") {
                    attrs.insert("fill-opacity", opacity);
                }
                let limit = match effective_align {
                    StrokeAlign::Inside if is_closed => self
                        .register_clip_path(node, w, h)?
                        .map(|id| ("clip-path", id)),
                    StrokeAlign::Outside if is_closed => self
                        .register_outside_stroke_mask(node, w, h, stroke, cached_path.as_ref())?
                        .map(|id| ("mask", id)),
                    _ => None,
                };
                if let Some((kind, id)) = limit {
                    attrs.insert(kind, format!("url(#{id})"));
                }
                if let Some(area) = area {
                    attrs.insert("d", path_text(&area));
                    write_indent(out, depth)?;
                    write_tag(out, "path", &attrs, true)?;
                    out.push('\n')?;
                }
                continue;
            }

            let Some(stroke_geom) = resolve_node_stroke_geometry(node, w, h, stroke)? else {
                continue;
            };
            let (whole_path, open_shape, weight, thin) = match stroke_geom {
                StrokeGeometry::BakedOutlines { outlines, .. } => {
                    attrs.remove("stroke");
                    attrs.insert("fill", paint_val.clone());
                    if let Some(opacity) = attrs.remove("stroke-opacity") {
                        attrs.insert("fill-opacity", opacity);
                    }
                    for (area, rule) in outlines {
                        let mut one = attrs.clone();
                        if rule == FillRule::EvenOdd {
                            one.insert("fill-rule", "evenodd".to_owned());
                        }
                        one.insert("d", path_to_svg_d(&area));
                        write_indent(out, depth)?;
                        write_tag(out, "path", &one, true)?;
                        out.push('\n')?;
                    }
                    continue;
                }
                StrokeGeometry::Centerline {
                    path,
                    open_shape,
                    weight,
                    thin,
                } => (path, open_shape, weight, thin),
            };
            let effective_align = if open_shape {
                StrokeAlign::Center
            } else {
                effective_align
            };
            if let Some(look) = node
                .stroke_look
                .as_deref()
                .filter(|look| look.has_variable_width() || look.has_wavering())
            {
                let eff_stroke = Stroke {
                    weight,
                    align: if open_shape {
                        StrokeAlign::Center
                    } else {
                        stroke.align
                    },
                    ..stroke.clone()
                };
                let outcome =
                    stroke_look_outline(&whole_path, &eff_stroke, open_shape, look, self.budget)?;
                for (code, msg) in outcome.diagnostics {
                    self.report(code, msg, node);
                }
                match outcome.outline {
                    StrokeLookResult::Drawn(area) => {
                        if let Some(area) = area {
                            attrs.remove("stroke");
                            attrs.insert("fill", paint_val.clone());
                            if let Some(opacity) = attrs.remove("stroke-opacity") {
                                attrs.insert("fill-opacity", opacity);
                            }
                            let limit = match effective_align {
                                StrokeAlign::Inside if !open_shape => self
                                    .register_clip_path(node, w, h)?
                                    .map(|id| ("clip-path", id)),
                                StrokeAlign::Outside if !open_shape => self
                                    .register_outside_stroke_mask(
                                        node,
                                        w,
                                        h,
                                        stroke,
                                        cached_path.as_ref(),
                                    )?
                                    .map(|id| ("mask", id)),
                                _ => None,
                            };
                            if let Some((kind, id)) = limit {
                                attrs.insert(kind, format!("url(#{id})"));
                            }
                            attrs.insert("d", path_to_svg_d(&area));
                            write_indent(out, depth)?;
                            write_tag(out, "path", &attrs, true)?;
                            out.push('\n')?;
                        }
                        continue;
                    }
                    StrokeLookResult::FallbackEven => {}
                }
            }
            let heads = Stroke {
                weight,
                ..stroke.clone()
            };
            let heads = build_arrow_caps_path_budgeted(&whole_path, &heads, self.budget)?;
            let is_whole = stroke.dash_pattern.is_empty() && heads.is_none();
            let dashes = if !is_whole {
                let line = line_between_heads(&whole_path, stroke.cap, weight);
                let dashes = match &line {
                    Some(line) => dashes_of(line, &stroke.dash_pattern, self.budget)?,
                    None => None,
                };
                dashes.map(|(dashes, _res)| dashes.into_owned())
            } else {
                None
            };
            let vector_centerline = (node.kind == NodeKind::Vector).then_some(&whole_path);
            let stroked_path = dashes.as_ref().or(vector_centerline);

            if !is_whole && dashes.is_none() {
                // Nothing is left between the heads.
            } else if let Some(thin) = &thin
                && is_whole
            {
                emit_thin_stroke(node, w, h, stroke, thin, attrs, out, depth)?;
            } else {
                match effective_align {
                    _ if thin.is_some() => {
                        apply_stroke_attrs(&mut attrs, stroke, weight);
                        emit_stroked_geometry(node, w, h, stroked_path, attrs, out, depth)?;
                    }
                    StrokeAlign::Center => {
                        apply_stroke_attrs(&mut attrs, stroke, stroke.weight);
                        emit_stroked_geometry(node, w, h, stroked_path, attrs, out, depth)?;
                    }
                    StrokeAlign::Inside => {
                        if let Some(clip_id) = self.register_clip_path(node, w, h)? {
                            attrs.insert("clip-path", format!("url(#{clip_id})"));
                            apply_stroke_attrs(&mut attrs, stroke, stroke.weight * 2.0);
                            emit_stroked_geometry(node, w, h, stroked_path, attrs, out, depth)?;
                        }
                    }
                    StrokeAlign::Outside => {
                        if let Some(mask_id) = self.register_outside_stroke_mask(
                            node,
                            w,
                            h,
                            stroke,
                            cached_path.as_ref(),
                        )? {
                            attrs.insert("mask", format!("url(#{mask_id})"));
                            apply_stroke_attrs(&mut attrs, stroke, stroke.weight * 2.0);
                            emit_stroked_geometry(node, w, h, stroked_path, attrs, out, depth)?;
                        }
                    }
                }
            }

            if let Some((heads, _res)) = &heads {
                let mut attrs = BTreeMap::new();
                attrs.insert("d", path_to_svg_d(heads));
                attrs.insert("fill", paint_val);
                if let Some(opacity) = stroke_opacity {
                    attrs.insert("fill-opacity", fmt_f32(opacity));
                }
                if let Some(blend) = css_blend {
                    attrs.insert("style", format!("mix-blend-mode:{blend}"));
                }
                write_indent(out, depth)?;
                write_tag(out, "path", &attrs, true)?;
                out.push('\n')?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn register_boolean_stroke_mask(
        &mut self,
        final_mask: &str,
        bx: f32,
        by: f32,
        bw: f32,
        bh: f32,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
        stroke: &Stroke,
    ) -> DesignResult<String> {
        let filter_id = self.alloc_id("bool-stroke-filter");
        let mut f_prims = BudgetedStringBuf::new(self.budget)?;
        let weight = stroke.weight.min(256.0);
        match stroke.align {
            StrokeAlign::Outside => {
                let r = fmt_f32(weight.max(0.5));
                let mut m_attrs = BTreeMap::new();
                m_attrs.insert("in", "SourceAlpha".to_owned());
                m_attrs.insert("operator", "dilate".to_owned());
                m_attrs.insert("radius", r);
                m_attrs.insert("result", "outer".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feMorphology", &m_attrs, true)?;
                f_prims.push('\n')?;

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "outer".to_owned());
                c_attrs.insert("in2", "SourceAlpha".to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feComposite", &c_attrs, true)?;
                f_prims.push('\n')?;
            }
            StrokeAlign::Inside => {
                let r = fmt_f32(weight.max(0.5));
                let mut m_attrs = BTreeMap::new();
                m_attrs.insert("in", "SourceAlpha".to_owned());
                m_attrs.insert("operator", "erode".to_owned());
                m_attrs.insert("radius", r);
                m_attrs.insert("result", "inner".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feMorphology", &m_attrs, true)?;
                f_prims.push('\n')?;

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "SourceAlpha".to_owned());
                c_attrs.insert("in2", "inner".to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feComposite", &c_attrs, true)?;
                f_prims.push('\n')?;
            }
            StrokeAlign::Center => {
                let r_out = (weight * 0.5).ceil().max(0.5);
                let r_in = (weight - r_out).max(0.0);
                let mut mo_attrs = BTreeMap::new();
                mo_attrs.insert("in", "SourceAlpha".to_owned());
                mo_attrs.insert("operator", "dilate".to_owned());
                mo_attrs.insert("radius", fmt_f32(r_out));
                mo_attrs.insert("result", "outer".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feMorphology", &mo_attrs, true)?;
                f_prims.push('\n')?;

                let inner_in = if r_in > 1e-4 {
                    let mut mi_attrs = BTreeMap::new();
                    mi_attrs.insert("in", "SourceAlpha".to_owned());
                    mi_attrs.insert("operator", "erode".to_owned());
                    mi_attrs.insert("radius", fmt_f32(r_in));
                    mi_attrs.insert("result", "inner".to_owned());
                    f_prims.push_str("      ")?;
                    write_tag(&mut f_prims, "feMorphology", &mi_attrs, true)?;
                    f_prims.push('\n')?;
                    "inner"
                } else {
                    "SourceAlpha"
                };

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "outer".to_owned());
                c_attrs.insert("in2", inner_in.to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feComposite", &c_attrs, true)?;
                f_prims.push('\n')?;
            }
        }
        let mut fl_attrs = BTreeMap::new();
        fl_attrs.insert("flood-color", "#ffffff".to_owned());
        fl_attrs.insert("flood-opacity", "1".to_owned());
        fl_attrs.insert("result", "white".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feFlood", &fl_attrs, true)?;
        f_prims.push('\n')?;

        let mut fin_attrs = BTreeMap::new();
        fin_attrs.insert("in", "white".to_owned());
        fin_attrs.insert("in2", "ring".to_owned());
        fin_attrs.insert("operator", "in".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &fin_attrs, true)?;
        f_prims.push('\n')?;

        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(sh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(sw));
        f_attrs.insert("x", fmt_f32(sx));
        f_attrs.insert("y", fmt_f32(sy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(f_prims.as_str())?;
        self.defs.push_str("    </filter>\n")?;

        let stroke_mask_id = self.alloc_id("bool-stroke-mask");
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(sh));
        m_attrs.insert("id", stroke_mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(sw));
        m_attrs.insert("x", fmt_f32(sx));
        m_attrs.insert("y", fmt_f32(sy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &m_attrs, false)?;
        self.defs.push('\n')?;

        let mut fg_attrs = BTreeMap::new();
        fg_attrs.insert("filter", format!("url(#{filter_id})"));
        write_indent(&mut self.defs, 3)?;
        write_tag(&mut self.defs, "g", &fg_attrs, false)?;
        self.defs.push('\n')?;
        emit_masked_rect(&mut self.defs, 4, bx, by, bw, bh, "#ffffff", final_mask)?;
        write_indent(&mut self.defs, 3)?;
        self.defs.push_str("</g>\n")?;
        self.defs.push_str("    </mask>\n")?;

        Ok(stroke_mask_id)
    }
}

pub(super) fn stroke_outer_pad(s: &Stroke, width_scale: f32, wave_wiggle: f32) -> f32 {
    if !s.weight.is_finite() || s.weight <= 0.0 {
        return 0.0;
    }
    let scale = if width_scale.is_finite() {
        width_scale.max(1.0)
    } else {
        1.0
    };
    let weight = s.weight * scale;
    let align_mult = match s.align {
        StrokeAlign::Outside => 1.0,
        StrokeAlign::Center => 0.5,
        StrokeAlign::Inside => 0.0,
    };
    let join_pad = if s.join == StrokeJoin::Miter {
        let miter = if s.miter_limit.is_finite() {
            s.miter_limit.max(1.0)
        } else {
            4.0
        };
        weight * align_mult * miter
    } else {
        weight * align_mult
    };
    let cap_weight = if CapShape::is_head(s.cap) {
        s.weight
    } else {
        weight
    };
    let cap_pad = cap_weight * CapShape::of(s.cap).reach;
    let wave_pad = wave_stroke_reach(s.weight, scale, wave_wiggle, s.align, false);
    let base = join_pad.max(weight * 0.5).max(cap_pad).max(wave_pad);
    if base.is_finite() {
        base.ceil() + 2.0
    } else {
        0.0
    }
}
