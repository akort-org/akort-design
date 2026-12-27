use std::collections::BTreeMap;

use tiny_skia::FillRule;

use crate::error::DesignResult;
use crate::ir::{
    BooleanOp, CapabilityDiagnostic, EffectKind, NodeId, NodeKind, NodeRecord, OccurrenceId,
    Transform2D,
};
use crate::layout::{
    ResolvedOccurrence, build_local_transform2d, compose_transform2d, resolve_occurrence,
    transform_point_2d,
};
use crate::raster::boolean_operands::{as_vector, boolean_shape};
use crate::raster::boolean_outline::{outline_of, skia_path};
use crate::raster::display_list::record_scene::undrawn_strokes;
use crate::raster::{
    build_vector_path, is_active_sibling_mask, is_identity_transform2d, path_to_svg_d,
    resolve_fill_rule, resolve_occurrence_box,
};

use super::defs::BooleanMaskOutcome;
use super::effects::{DropShadowParams, append_drop_shadow_primitives};
use super::xml_util::{
    BudgetedStringBuf, build_svg_node_transform, emit_boolean_silhouette, fmt_f32,
    format_svg_transform2d, has_layout_box, invert_transform2d, write_indent, write_tag,
};
use super::{BooleanRenderSource, ResolvedNodeTransforms, SvgExportContext};

impl<'a> SvgExportContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_occurrence_transforms(
        &self,
        occ_id: &OccurrenceId,
        node: &NodeRecord,
        abs_x: f32,
        abs_y: f32,
        w: f32,
        h: f32,
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
        override_root_world_ts: Option<Transform2D>,
    ) -> ResolvedNodeTransforms {
        let crop_ts = Transform2D {
            m02: -crop_shift.0,
            m12: -crop_shift.1,
            ..Transform2D::identity()
        };

        if let Some(forced_world_ts) = override_root_world_ts {
            let svg_ts = compose_transform2d(crop_ts, forced_world_ts);
            return ResolvedNodeTransforms {
                world_ts: forced_world_ts,
                local_ts: forced_world_ts,
                svg_transform: format_svg_transform2d(svg_ts),
            };
        }

        if let Some(stored_world_ts) = self.resolved.world_transforms.get(occ_id).copied() {
            if let Some(p_world_ts) = parent_world_ts {
                if let Some(inv_p) = invert_transform2d(p_world_ts) {
                    let local_ts = compose_transform2d(inv_p, stored_world_ts);
                    return ResolvedNodeTransforms {
                        world_ts: stored_world_ts,
                        local_ts,
                        svg_transform: format_svg_transform2d(local_ts),
                    };
                }
                let (lx, ly) = match parent_origin {
                    Some((px, py)) => (abs_x - px, abs_y - py),
                    None => (abs_x, abs_y),
                };
                let local_ts = build_local_transform2d(lx, ly, w, h, node);
                return ResolvedNodeTransforms {
                    world_ts: stored_world_ts,
                    local_ts,
                    svg_transform: build_svg_node_transform(lx, ly, w, h, node),
                };
            }
            let svg_ts = compose_transform2d(crop_ts, stored_world_ts);
            return ResolvedNodeTransforms {
                world_ts: stored_world_ts,
                local_ts: stored_world_ts,
                svg_transform: format_svg_transform2d(svg_ts),
            };
        }

        if let Some(p_world_ts) = parent_world_ts {
            // LayoutBox.x/y is ancestor-transformed, whereas raw node fallback offsets are parent-local.
            let (lx, ly) = if has_layout_box(self.resolved, occ_id, node)
                && !is_identity_transform2d(p_world_ts)
                && let Some(inv_p) = invert_transform2d(p_world_ts)
            {
                transform_point_2d(inv_p, abs_x, abs_y)
            } else {
                match parent_origin {
                    Some((px, py)) => (abs_x - px, abs_y - py),
                    None => (abs_x, abs_y),
                }
            };
            let local_ts = build_local_transform2d(lx, ly, w, h, node);
            let world_ts = compose_transform2d(p_world_ts, local_ts);
            return ResolvedNodeTransforms {
                world_ts,
                local_ts,
                svg_transform: build_svg_node_transform(lx, ly, w, h, node),
            };
        }

        let local_ts = build_local_transform2d(abs_x, abs_y, w, h, node);
        ResolvedNodeTransforms {
            world_ts: local_ts,
            local_ts,
            svg_transform: build_svg_node_transform(
                abs_x - crop_shift.0,
                abs_y - crop_shift.1,
                w,
                h,
                node,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_occurrence(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
        override_root_world_ts: Option<Transform2D>,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let Some(resolved_occ) = resolve_occurrence(self.doc, self.resolved, occ_id, source_id)
        else {
            return Ok(());
        };
        let node = resolved_occ.node.as_ref();
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }

        let (abs_x, abs_y, w, h) =
            resolve_occurrence_box(self.resolved, &resolved_occ.occ_id, node, parent_origin);
        let transforms = self.resolve_occurrence_transforms(
            &resolved_occ.occ_id,
            node,
            abs_x,
            abs_y,
            w,
            h,
            parent_origin,
            parent_world_ts,
            crop_shift,
            override_root_world_ts,
        );

        self.record_unsupported_effects(node);
        if let Some(limited) = resolved_occ.limit_diagnostic() {
            self.push_diagnostic_dedup(limited);
        }

        let boolean_source = if node.kind == NodeKind::BooleanOperation {
            self.prepare_boolean_operation(
                &resolved_occ,
                (abs_x, abs_y),
                transforms.world_ts,
                crop_shift,
                w,
                h,
            )?
        } else {
            None
        };

        let filter_id = if node.kind == NodeKind::BooleanOperation {
            if let Some(src) = boolean_source.as_ref() {
                self.register_boolean_layer_blur_filter(node, src.bounds())?
            } else {
                None
            }
        } else {
            self.register_effects_filter(node, w, h)?
        };

        let mut g_attrs = BTreeMap::new();
        g_attrs.insert("data-node-id", node.id.as_str().to_owned());
        if !node.name.is_empty() {
            g_attrs.insert("data-name", node.name.clone());
        }
        if let Some(ts) = transforms.svg_transform {
            g_attrs.insert("transform", ts);
        }
        if (node.opacity - 1.0).abs() > 1e-4 {
            g_attrs.insert("opacity", fmt_f32(node.opacity.clamp(0.0, 1.0)));
        }
        if let Some(css_blend) = self.blend_mode_to_css_with_diag(node.blend_mode, &node.id) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        if let Some(fid) = filter_id {
            g_attrs.insert("filter", format!("url(#{fid})"));
        }

        write_indent(out, depth)?;
        write_tag(out, "g", &g_attrs, false)?;
        out.push('\n')?;

        let what = match node.kind {
            NodeKind::Text | NodeKind::TextPath => Some("text in an SVG"),
            NodeKind::Icon => Some("icon"),
            _ => None,
        };
        for (code, message) in what.iter().flat_map(|what| undrawn_strokes(node, what)) {
            self.report(code, message, node);
        }
        match node.kind {
            NodeKind::Text | NodeKind::TextPath => {
                if node.kind == NodeKind::TextPath {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "TextPathFallback".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: "TextPath exported using linear text fallback".to_owned(),
                    });
                }
                if let Some(text) = &node.text {
                    self.emit_text(node, text, w, h, out, depth + 1)?;
                }
            }
            NodeKind::Icon => {
                self.emit_icon(node, w, h, out, depth + 1)?;
            }
            NodeKind::BooleanOperation => {
                if let Some(source) = boolean_source {
                    self.emit_boolean_operation(node, &source, w, h, out, depth + 1)?;
                }
            }
            _ => {
                self.emit_shape_fills_and_strokes(node, w, h, out, depth + 1)?;
            }
        }

        if node.kind != NodeKind::BooleanOperation && !resolved_occ.children.is_empty() {
            let mut ordered = resolved_occ.children;
            if node
                .auto_layout
                .as_ref()
                .is_some_and(|al| al.reverse_z_index)
            {
                ordered.reverse();
            }

            let clip_id = if node.clips_content {
                self.register_clip_path(node, w, h)?
            } else {
                None
            };

            if !node.clips_content || clip_id.is_some() {
                let child_depth = if let Some(cid) = &clip_id {
                    let mut clip_attrs = BTreeMap::new();
                    clip_attrs.insert("clip-path", format!("url(#{cid})"));
                    write_indent(out, depth + 1)?;
                    write_tag(out, "g", &clip_attrs, false)?;
                    out.push('\n')?;
                    depth + 2
                } else {
                    depth + 1
                };

                self.emit_children_with_masks(
                    &ordered,
                    Some((abs_x, abs_y)),
                    Some(transforms.world_ts),
                    crop_shift,
                    out,
                    child_depth,
                )?;

                if clip_id.is_some() {
                    write_indent(out, depth + 1)?;
                    out.push_str("</g>\n")?;
                }
            }
        }

        write_indent(out, depth)?;
        out.push_str("</g>\n")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_children_with_masks(
        &mut self,
        ordered: &[(OccurrenceId, NodeId)],
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let mut active_mask = false;
        for (at, (child_occ, child_source)) in ordered.iter().enumerate() {
            let Some(child_resolved) =
                resolve_occurrence(self.doc, self.resolved, child_occ, child_source)
            else {
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible {
                continue;
            }
            if is_active_sibling_mask(child_node) {
                if active_mask {
                    write_indent(out, depth)?;
                    out.push_str("</g>\n")?;
                }
                let mask_id = self.register_sibling_mask(
                    (&child_resolved.occ_id, &child_resolved.source_id),
                    &ordered[at..],
                    child_node,
                    parent_origin,
                    parent_world_ts,
                    crop_shift,
                )?;
                let mut mask_attrs = BTreeMap::new();
                mask_attrs.insert("mask", format!("url(#{mask_id})"));
                write_indent(out, depth)?;
                write_tag(out, "g", &mask_attrs, false)?;
                out.push('\n')?;
                active_mask = true;
                continue;
            }
            if child_node.opacity <= 0.0 {
                continue;
            }
            let cur_depth = if active_mask { depth + 1 } else { depth };
            self.emit_occurrence(
                child_occ,
                child_source,
                parent_origin,
                parent_world_ts,
                crop_shift,
                None,
                out,
                cur_depth,
            )?;
        }
        if active_mask {
            write_indent(out, depth)?;
            out.push_str("</g>\n")?;
        }
        Ok(())
    }

    fn register_boolean_drop_shadow_filter(
        &mut self,
        bounds: (f32, f32, f32, f32),
        params: &DropShadowParams,
    ) -> DesignResult<String> {
        let (bx, by, bw, bh) = bounds;
        let pad = params.offset_x.abs().max(params.offset_y.abs())
            + (params.radius * 1.5).max(0.0)
            + params.spread.abs()
            + 4.0;
        let pad = if pad.is_finite() { pad } else { 4.0 };
        let (fx, fy, fw, fh) = (bx - pad, by - pad, bw + 2.0 * pad, bh + 2.0 * pad);

        let filter_id = self.alloc_id("bool-ds-filter");
        let mut f_prims = BudgetedStringBuf::new(self.budget)?;
        append_drop_shadow_primitives(&mut f_prims, "SourceAlpha", "", None, params)?;

        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(fh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(fw));
        f_attrs.insert("x", fmt_f32(fx));
        f_attrs.insert("y", fmt_f32(fy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(f_prims.as_str())?;
        self.defs.push_str("    </filter>\n")?;

        Ok(filter_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_boolean_operation(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        parent_world_ts: Transform2D,
        crop_shift: (f32, f32),
        w: f32,
        h: f32,
    ) -> DesignResult<Option<BooleanRenderSource>> {
        self.report_missing_operands(occ, 0);
        match self.register_boolean_mask(occ, abs_origin, parent_world_ts, crop_shift, w, h, 0)? {
            BooleanMaskOutcome::Mask((final_mask, bounds)) => {
                let outline = if occ.node.strokes.is_empty() {
                    Ok(None)
                } else {
                    self.boolean_outline(occ, abs_origin)?
                };
                return Ok(Some(BooleanRenderSource::Mask {
                    final_mask,
                    bounds,
                    outline,
                }));
            }
            BooleanMaskOutcome::Empty => return Ok(None),
            BooleanMaskOutcome::FallbackStored | BooleanMaskOutcome::NoChildren => {}
        }
        let Some(path) = occ
            .node
            .vector
            .as_ref()
            .and_then(|v| build_vector_path(&v.path_commands))
        else {
            return Ok(None);
        };
        let path_d = path_to_svg_d(&path);
        if path_d.is_empty() {
            return Ok(None);
        }
        let b = path.bounds();
        let bounds = if b.left().is_finite()
            && b.top().is_finite()
            && b.width().is_finite()
            && b.height().is_finite()
        {
            (b.left(), b.top(), b.width().max(1.0), b.height().max(1.0))
        } else {
            (0.0, 0.0, w.max(1.0), h.max(1.0))
        };
        Ok(Some(BooleanRenderSource::Vector { path_d, bounds }))
    }

    /// The line that the strokes of a Boolean follow, or why it was not found.
    fn boolean_outline(
        &self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
    ) -> DesignResult<Result<Option<tiny_skia::Path>, &'static str>> {
        let to_space = kurbo::Affine::IDENTITY;
        let (doc, resolved) = (self.doc, self.resolved);
        let shape = boolean_shape(doc, resolved, occ, abs_origin, to_space, self.budget, 0)?;
        let outline = shape.map_or(Ok(None), |shape| outline_of(&shape));
        Ok(outline.map(|outline| outline.and_then(|line| skia_path(&line, to_space))))
    }

    pub(super) fn note_approximate_boolean(&mut self, node: &NodeRecord, problem: &str) {
        let message = format!("the stroke in or around this Boolean is approximated: {problem}");
        self.report("BooleanStrokeApproximation", message, node);
    }

    /// Reports a mask with fewer pixels than the `size` of its Boolean asks for.
    pub(super) fn report_shrunk_mask(&mut self, node: &NodeRecord, size: [f32; 2], px: [u32; 2]) {
        let [w, h] = size.map(|side| side.max(1.0).ceil());
        if w > px[0] as f32 || h > px[1] as f32 {
            let message = format!(
                "the mask of this Boolean needs {w}x{h} px and is drawn with {}x{} px, the most that the CPU may, so its edges are coarser",
                px[0], px[1]
            );
            self.report("BooleanMaskDownscaled", message, node);
        }
    }

    fn emit_boolean_operation(
        &mut self,
        node: &NodeRecord,
        source: &BooleanRenderSource,
        w: f32,
        h: f32,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let op_name = match node.boolean_op.unwrap_or(BooleanOp::Union) {
            BooleanOp::Union => "union",
            BooleanOp::Subtract => "subtract",
            BooleanOp::Intersect => "intersect",
            BooleanOp::Exclude => "exclude",
        };
        let bounds = source.bounds();
        let is_evenodd = resolve_fill_rule(node) == FillRule::EvenOdd;
        let vec_node = if matches!(source, BooleanRenderSource::Vector { .. })
            && (!node.fills.is_empty() || !node.strokes.is_empty())
        {
            let mut cloned = node.clone();
            cloned.kind = NodeKind::Vector;
            Some(cloned)
        } else {
            None
        };

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                show_shadow_behind_node,
            } = &effect.kind
            {
                let ds_filter_id = self.register_boolean_drop_shadow_filter(
                    bounds,
                    &DropShadowParams {
                        color: *color,
                        offset_x: *offset_x,
                        offset_y: *offset_y,
                        radius: *radius,
                        spread: *spread,
                        show_shadow_behind_node: *show_shadow_behind_node,
                    },
                )?;
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("data-boolean-drop-shadow", "true".to_owned());
                g_attrs.insert("data-boolean-op", op_name.to_owned());
                g_attrs.insert("filter", format!("url(#{ds_filter_id})"));
                if let Some(css_blend) =
                    self.blend_mode_to_css_with_diag(effect.blend_mode, &node.id)
                {
                    g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                write_indent(out, depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
                emit_boolean_silhouette(out, depth + 1, source, is_evenodd)?;
                write_indent(out, depth)?;
                out.push_str("</g>\n")?;
            }
        }

        if !node.fills.is_empty() {
            match source {
                BooleanRenderSource::Mask {
                    final_mask,
                    bounds: (bx, by, bw, bh),
                    ..
                } => {
                    let (bx, by, bw, bh) = (*bx, *by, *bw, *bh);
                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("data-boolean-op", op_name.to_owned());
                    g_attrs.insert("mask", format!("url(#{final_mask})"));
                    write_indent(out, depth)?;
                    write_tag(out, "g", &g_attrs, false)?;
                    out.push('\n')?;

                    let paint_w = if w > 0.0 { w } else { bw };
                    let paint_h = if h > 0.0 { h } else { bh };
                    for fill in &node.fills {
                        self.emit_paint_in_rect(
                            node,
                            (bx, by, bw, bh),
                            paint_w,
                            paint_h,
                            fill,
                            out,
                            depth + 1,
                        )?;
                    }

                    write_indent(out, depth)?;
                    out.push_str("</g>\n")?;
                }
                BooleanRenderSource::Vector { .. } => {
                    if let Some(vec_node) = &vec_node {
                        for fill in &node.fills {
                            self.emit_single_fill(vec_node, w, h, fill, out, depth)?;
                        }
                    }
                }
            }
        }

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = &effect.kind
            {
                let is_filter_id = self.register_boolean_inner_shadow_filter(
                    bounds,
                    *color,
                    (*offset_x, *offset_y),
                    (*radius, *spread),
                )?;
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("data-boolean-inner-shadow", "true".to_owned());
                g_attrs.insert("data-boolean-op", op_name.to_owned());
                g_attrs.insert("filter", format!("url(#{is_filter_id})"));
                if let Some(css_blend) =
                    self.blend_mode_to_css_with_diag(effect.blend_mode, &node.id)
                {
                    g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                write_indent(out, depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
                emit_boolean_silhouette(out, depth + 1, source, is_evenodd)?;
                write_indent(out, depth)?;
                out.push_str("</g>\n")?;
            }
        }

        match source {
            BooleanRenderSource::Mask {
                outline: Ok(outline),
                ..
            } => {
                let area = as_vector(node, outline.as_ref(), [w, h]);
                if outline.is_some() {
                    self.emit_shape_strokes(&area, w, h, out, depth)?;
                }
            }
            BooleanRenderSource::Mask {
                final_mask,
                bounds: (bx, by, bw, bh),
                outline: Err(problem),
            } => {
                self.note_approximate_boolean(node, problem);
                let (bx, by, bw, bh) = (*bx, *by, *bw, *bh);
                let paint_w = if w > 0.0 { w } else { bw };
                let paint_h = if h > 0.0 { h } else { bh };
                for stroke in &node.strokes {
                    if !stroke.paint.visible || stroke.paint.opacity <= 0.0 || stroke.weight <= 0.0
                    {
                        continue;
                    }
                    let pad = stroke.weight.min(256.0).ceil().max(1.0) + 2.0;
                    let sx = bx - pad;
                    let sy = by - pad;
                    let sw = bw + 2.0 * pad;
                    let sh = bh + 2.0 * pad;
                    let stroke_mask_id = self.register_boolean_stroke_mask(
                        final_mask, bx, by, bw, bh, sx, sy, sw, sh, stroke,
                    )?;

                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("data-boolean-op", op_name.to_owned());
                    g_attrs.insert("data-boolean-stroke", "true".to_owned());
                    g_attrs.insert("mask", format!("url(#{stroke_mask_id})"));
                    write_indent(out, depth)?;
                    write_tag(out, "g", &g_attrs, false)?;
                    out.push('\n')?;

                    // Anchor stroke gradients and image fills to the Boolean node's authored (0..w, 0..h) box.
                    self.emit_paint_in_rect(
                        node,
                        (sx, sy, sw, sh),
                        paint_w,
                        paint_h,
                        &stroke.paint,
                        out,
                        depth + 1,
                    )?;

                    write_indent(out, depth)?;
                    out.push_str("</g>\n")?;
                }
            }
            BooleanRenderSource::Vector { .. } => {
                if let Some(vec_node) = &vec_node {
                    self.emit_shape_strokes(vec_node, w, h, out, depth)?;
                }
            }
        }
        Ok(())
    }
}
