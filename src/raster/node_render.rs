use tiny_skia::{FillRule, FilterQuality, Mask, Path, PathSegment, Pixmap, PixmapPaint, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, CapabilityDiagnostic, CornerRadii, EffectKind, NodeId, NodeKind, NodeRecord,
    OccurrenceId, Paint, PaintKind, StrokeAlign,
};
use crate::layout::resolve_occurrence;

use super::effects::clamp_effect_sigma;
use super::geometry::{
    build_vector_path_checked, scale_vector_path_for_node, vector_scale_transform,
};
use super::images::collect_node_paint_diagnostics;
use super::masks::intersect_mask_in_place;
use super::surface::lerp_premul_pixel;
use super::text_render::PreservedTextDraw;
use super::{
    MemoryReservation, RenderSession, build_rounded_rect_path, fill_rule_from_str, paint,
    resolve_fill_rule, resolve_occurrence_box,
};

impl<'a> RenderSession<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_occurrence(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_ts: Transform,
        parent_origin: Option<(f32, f32)>,
        override_world_ts: Option<Transform>,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let Some(resolved_occ) = resolve_occurrence(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ_id,
            source_id,
        ) else {
            return Ok(());
        };
        let node = resolved_occ.node.as_ref();
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }
        if self.should_cull_occurrence_for_band(
            &resolved_occ,
            override_world_ts,
            clip_mask,
            target.height(),
        ) {
            return Ok(());
        }

        let (abs_x, abs_y, w, h) = resolve_occurrence_box(
            self.rasterizer.resolved,
            &resolved_occ.occ_id,
            node,
            parent_origin,
        );
        let world_ts = self.resolve_occurrence_canvas_transform(
            &resolved_occ.occ_id,
            node,
            parent_ts,
            parent_origin,
            override_world_ts,
            abs_x,
            abs_y,
            w,
            h,
        );

        let layer_blur_radius =
            node.effects
                .iter()
                .filter(|e| e.visible)
                .find_map(|e| match e.kind {
                    EffectKind::LayerBlur { radius } if radius.is_finite() && radius > 0.0 => {
                        Some(radius)
                    }
                    _ => None,
                });
        for effect in &node.effects {
            if effect.visible
                && let EffectKind::Exotic { kind, .. } = &effect.kind
            {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedEffectDiagnostic".to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message: format!(
                        "unsupported exotic effect `{kind}` skipped during rasterization"
                    ),
                });
            }
        }

        if node.blend_mode == BlendMode::PassThrough
            && (layer_blur_radius.is_some() || (node.opacity - 1.0).abs() > 1e-4)
        {
            let cw = target.width();
            let ch = target.height();
            let Some((roi_x, roi_y, roi_w, roi_h)) = self.compute_pass_through_roi(
                &resolved_occ,
                world_ts,
                (abs_x, abs_y),
                w,
                h,
                cw,
                ch,
                layer_blur_radius,
            ) else {
                return Ok(());
            };
            let (mut blended, blended_res) = self.alloc_pixmap_evicting(roi_w, roi_h)?;
            {
                let target_data = target.data();
                let blended_data = blended.data_mut();
                let cw_usize = cw as usize;
                let rw_usize = roi_w as usize;
                let rx_usize = roi_x as usize;
                let ry_usize = roi_y as usize;
                for ly in 0..roi_h as usize {
                    let src_off = ((ry_usize + ly) * cw_usize + rx_usize) * 4;
                    let dst_off = ly * rw_usize * 4;
                    blended_data[dst_off..dst_off + rw_usize * 4]
                        .copy_from_slice(&target_data[src_off..src_off + rw_usize * 4]);
                }
            }

            let saved_viewport_ts = self.viewport_ts;
            self.viewport_ts = saved_viewport_ts.post_translate(-(roi_x as f32), -(roi_y as f32));
            let roi_world_ts = world_ts.post_translate(-(roi_x as f32), -(roi_y as f32));
            let render_res = (|| -> DesignResult<()> {
                self.apply_background_blurs(&mut blended, node, w, h, roi_world_ts, None, 1.0)?;
                self.render_node_content_without_bg_blur(
                    &mut blended,
                    &resolved_occ.occ_id,
                    &resolved_occ.source_id,
                    node,
                    &resolved_occ.children,
                    roi_world_ts,
                    (abs_x, abs_y),
                    w,
                    h,
                    None,
                )
            })();
            self.viewport_ts = saved_viewport_ts;
            render_res?;

            let alpha = node.opacity.clamp(0.0, 1.0);
            if let Some(radius) = layer_blur_radius {
                let sigma = clamp_effect_sigma(radius, self.scale);
                if sigma > 0.05 {
                    self.blur_and_blend_pass_through_roi(
                        target, &blended, roi_x, roi_y, sigma, alpha, clip_mask,
                    )?;
                    drop(blended);
                    drop(blended_res);
                    return Ok(());
                }
            }

            let cw_usize = cw as usize;
            let rw_usize = roi_w as usize;
            let rx_usize = roi_x as usize;
            let ry_usize = roi_y as usize;
            let clip_data = clip_mask.and_then(|m| {
                if m.width() == cw && m.height() == ch {
                    Some(m.data())
                } else {
                    None
                }
            });
            let blended_pixels = blended.pixels();
            let target_pixels = target.pixels_mut();
            for ly in 0..roi_h as usize {
                let dst_row = (ry_usize + ly) * cw_usize;
                let src_row = ly * rw_usize;
                for lx in 0..rw_usize {
                    let dst_idx = dst_row + rx_usize + lx;
                    let eff_alpha = match clip_data {
                        Some(cd) => {
                            let cov = cd[dst_idx];
                            if cov == 0 {
                                continue;
                            }
                            alpha * (f32::from(cov) / 255.0)
                        }
                        None => alpha,
                    };
                    if eff_alpha <= 0.0 {
                        continue;
                    }
                    let dst = &mut target_pixels[dst_idx];
                    let src = blended_pixels[src_row + lx];
                    if *dst == src {
                        continue;
                    }
                    *dst = lerp_premul_pixel(*dst, src, eff_alpha);
                }
            }
            drop(blended);
            drop(blended_res);
            return Ok(());
        }

        let has_children = !resolved_occ.children.is_empty();
        let needs_isolation = layer_blur_radius.is_some()
            || (node.opacity - 1.0).abs() > 1e-4
            || match node.blend_mode {
                BlendMode::PassThrough => false,
                BlendMode::Normal => has_children,
                _ => true,
            };

        if !needs_isolation {
            return self.render_node_content(
                target,
                &resolved_occ.occ_id,
                &resolved_occ.source_id,
                node,
                &resolved_occ.children,
                world_ts,
                (abs_x, abs_y),
                w,
                h,
                clip_mask,
            );
        }

        let opacity = node.opacity.clamp(0.0, 1.0);
        let has_bg_blur = node.effects.iter().any(|e| {
            e.visible
                && matches!(e.kind, EffectKind::BackgroundBlur { radius } if radius.is_finite() && radius > 0.0)
        });

        let (mut layer, _layer_res) =
            self.alloc_pixmap_evicting(target.width(), target.height())?;
        self.render_node_content_without_bg_blur(
            &mut layer,
            &resolved_occ.occ_id,
            &resolved_occ.source_id,
            node,
            &resolved_occ.children,
            world_ts,
            (abs_x, abs_y),
            w,
            h,
            None,
        )?;

        if let Some(radius) = layer_blur_radius {
            let sigma = clamp_effect_sigma(radius, self.scale);
            self.run_with_image_eviction_retry(|budget| {
                paint::gaussian_blur_pixmap(&mut layer, sigma, budget)
            })?;
        }

        if has_bg_blur && node.blend_mode == BlendMode::Normal {
            return self.composite_isolated_normal_with_bg_blur(
                target, &layer, node, w, h, world_ts, opacity, clip_mask,
            );
        }

        if has_bg_blur {
            self.apply_background_blurs(target, node, w, h, world_ts, clip_mask, opacity)?;
        }

        if paint::is_custom_blend_mode(node.blend_mode) {
            paint::composite_custom_blend(
                target,
                &layer,
                0,
                0,
                opacity,
                node.blend_mode,
                clip_mask,
            );
        } else {
            let pp = PixmapPaint {
                opacity,
                blend_mode: paint::map_blend_mode(node.blend_mode),
                quality: FilterQuality::Nearest,
            };
            target.draw_pixmap(0, 0, layer.as_ref(), &pp, Transform::identity(), clip_mask);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_node_content(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        self.apply_background_blurs(target, node, w, h, world_ts, clip_mask, 1.0)?;
        self.render_node_content_without_bg_blur(
            target, occ_id, source_id, node, children, world_ts, abs_origin, w, h, clip_mask,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_node_content_without_bg_blur(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        if node.kind == NodeKind::BooleanOperation {
            return self.render_boolean_operation(
                target, node, children, world_ts, abs_origin, w, h, clip_mask,
            );
        }

        let shape_path = self.build_node_path_for_session(node, w, h)?;
        let fill_rule = resolve_fill_rule(node);

        if let Some(path) = &shape_path {
            self.apply_drop_shadows(target, node, path, fill_rule, world_ts, clip_mask)?;
        }

        match node.kind {
            NodeKind::Text => {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                let saved_valid = self.is_saved_text_glyphs_valid(occ_id, source_id, node);
                let preserved_ctx = PreservedTextDraw {
                    occ_id,
                    source_id,
                    node,
                    w,
                    h,
                    world_ts,
                    clip_mask,
                };
                let rendered_saved = saved_valid
                    && (self.render_preserved_derived_text_glyphs(target, &preserved_ctx)?
                        || self.render_prepared_text_glyphs(
                            target, occ_id, source_id, node, w, h, world_ts, clip_mask,
                        )?);
                if !rendered_saved && let Some(text) = &node.text {
                    self.render_text(target, node, text, w, h, world_ts, clip_mask)?;
                }
            }
            NodeKind::TextPath => {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                let saved_valid = self.is_saved_text_glyphs_valid(occ_id, source_id, node);
                let preserved_ctx = PreservedTextDraw {
                    occ_id,
                    source_id,
                    node,
                    w,
                    h,
                    world_ts,
                    clip_mask,
                };
                let rendered_saved = saved_valid
                    && (self.render_preserved_derived_text_glyphs(target, &preserved_ctx)?
                        || self.render_prepared_text_glyphs(
                            target, occ_id, source_id, node, w, h, world_ts, clip_mask,
                        )?);
                if !rendered_saved {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "TextPathFallback".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: "TextPath rendered using linear text fallback".to_owned(),
                    });
                    if let Some(text) = &node.text {
                        self.render_text(target, node, text, w, h, world_ts, clip_mask)?;
                    }
                }
            }
            NodeKind::Icon => {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                self.render_icon(target, node, w, h, world_ts, clip_mask)?;
            }
            _ => {
                // Re-stroke resized vectors from their vectorNetworkBlob centerline so stroke.weight stays unscaled.
                let resized_vector_stroke_path = if node.kind == NodeKind::Vector
                    && let Some(scale_ts) = vector_scale_transform(node, w, h)
                    && node
                        .strokes
                        .iter()
                        .any(|s| s.paint.visible && s.paint.opacity > 0.0 && s.weight > 0.0)
                    && let Some(net_idx) = node.vector.as_ref().and_then(|v| v.network_blob_index)
                {
                    self.decode_resized_vector_stroke_path(
                        node, source_id, net_idx, w, h, scale_ts,
                    )?
                } else {
                    None
                };
                let mut baked_stroke_paths: Option<Vec<(Path, FillRule)>> =
                    if resized_vector_stroke_path.is_none()
                        && node.kind == NodeKind::Vector
                        && let Some(vec_data) = node.vector.as_ref()
                        && !vec_data.baked_stroke_paths.is_empty()
                    {
                        let mut paths = Vec::new();
                        for (i, cmd) in vec_data.baked_stroke_paths.iter().enumerate() {
                            let rule = vec_data
                                .baked_stroke_windings
                                .get(i)
                                .map_or(fill_rule, |w| fill_rule_from_str(w));
                            if let Some(p) = self
                                .build_vector_path_for_node(
                                    std::slice::from_ref(cmd),
                                    node.id.as_str(),
                                )
                                .and_then(|p| scale_vector_path_for_node(node, p, w, h))
                            {
                                paths.push((p, rule));
                            }
                        }
                        (!paths.is_empty()).then_some(paths)
                    } else {
                        None
                    };
                let mut _legacy_baked_paths_res: Option<MemoryReservation> = None;
                if resized_vector_stroke_path.is_none()
                    && baked_stroke_paths.is_none()
                    && node.kind == NodeKind::Vector
                    && let Some(vec_data) = node.vector.as_ref()
                    && !vec_data.stroke_path_commands.is_empty()
                    && let Some(preserved) = self.rasterizer.doc.preserved.as_deref()
                    && let Some(guid) = node
                        .wire_guid
                        .or_else(|| preserved.source_to_wire.get(&node.id).copied())
                    && preserved.has_wire_node(guid)
                {
                    let matched_opt = {
                        let budget = self.budget.clone();
                        let limits = self.rasterizer.limits;
                        match self.ensure_wire_reader()? {
                            Some((reader, schema)) => {
                                crate::kiwi::convert::match_preserved_stroke_geometry_with_reader(
                                    reader,
                                    schema,
                                    preserved,
                                    guid,
                                    &vec_data.stroke_path_commands,
                                    &budget,
                                    &limits,
                                )
                            }
                            None => Ok(None),
                        }
                    };
                    let matched_opt = match matched_opt {
                        Ok(val) => val,
                        Err(DesignError::LimitExceeded { .. })
                            if !self.decoded_images.is_empty() =>
                        {
                            self.evict_decoded_images_until(usize::MAX, None, None);
                            let budget = self.budget.clone();
                            let limits = self.rasterizer.limits;
                            match self.ensure_wire_reader()? {
                                Some((reader, schema)) => {
                                    crate::kiwi::convert::match_preserved_stroke_geometry_with_reader(
                                        reader,
                                        schema,
                                        preserved,
                                        guid,
                                        &vec_data.stroke_path_commands,
                                        &budget,
                                        &limits,
                                    )?
                                }
                                None => None,
                            }
                        }
                        Err(err) => return Err(err),
                    };
                    if let Some((matched, _matched_res)) = matched_opt {
                        let est_paths_bytes = vec_data
                            .stroke_path_commands
                            .iter()
                            .try_fold(0_usize, |acc, cmd| {
                                let path_est = cmd
                                    .len()
                                    .checked_mul(16)?
                                    .max(128)
                                    .checked_add(std::mem::size_of::<(Path, FillRule)>())?;
                                acc.checked_add(path_est)
                            })
                            .ok_or(DesignError::LimitExceeded {
                                limit: "MAX_PEAK_REQUEST_BYTES",
                                actual: u64::MAX,
                                max: self.budget.limit_bytes() as u64,
                            })?;
                        let mut paths_res = self.budget.try_reserve(est_paths_bytes)?;
                        let mut paths: Vec<(Path, FillRule)> = Vec::new();
                        paths.reserve_exact(vec_data.stroke_path_commands.len());
                        let mut retained_path_heap = 0_usize;
                        for (cmd, (rule, _)) in
                            vec_data.stroke_path_commands.iter().zip(matched.iter())
                        {
                            if let Some(p) = self
                                .build_vector_path_for_node(
                                    std::slice::from_ref(cmd),
                                    node.id.as_str(),
                                )
                                .and_then(|p| scale_vector_path_for_node(node, p, w, h))
                            {
                                let verbs_cap = p
                                    .verbs()
                                    .len()
                                    .checked_next_power_of_two()
                                    .unwrap_or(usize::MAX)
                                    .max(4);
                                let points_cap = p
                                    .points()
                                    .len()
                                    .checked_next_power_of_two()
                                    .unwrap_or(usize::MAX)
                                    .max(4);
                                let path_heap = points_cap
                                    .checked_mul(std::mem::size_of::<tiny_skia::Point>())
                                    .and_then(|b| b.checked_add(verbs_cap))
                                    .ok_or(DesignError::LimitExceeded {
                                        limit: "MAX_PEAK_REQUEST_BYTES",
                                        actual: u64::MAX,
                                        max: self.budget.limit_bytes() as u64,
                                    })?;
                                retained_path_heap = retained_path_heap
                                    .checked_add(path_heap)
                                    .ok_or(DesignError::LimitExceeded {
                                        limit: "MAX_PEAK_REQUEST_BYTES",
                                        actual: u64::MAX,
                                        max: self.budget.limit_bytes() as u64,
                                    })?;
                                paths.push((p, fill_rule_from_str(rule)));
                            }
                        }
                        let vec_backing = paths
                            .capacity()
                            .checked_mul(std::mem::size_of::<(Path, FillRule)>())
                            .ok_or(DesignError::LimitExceeded {
                                limit: "MAX_PEAK_REQUEST_BYTES",
                                actual: u64::MAX,
                                max: self.budget.limit_bytes() as u64,
                            })?;
                        let total_retained = retained_path_heap.checked_add(vec_backing).ok_or(
                            DesignError::LimitExceeded {
                                limit: "MAX_PEAK_REQUEST_BYTES",
                                actual: u64::MAX,
                                max: self.budget.limit_bytes() as u64,
                            },
                        )?;
                        if total_retained > paths_res.bytes() {
                            paths_res.resize(total_retained)?;
                        }
                        if !paths.is_empty() {
                            _legacy_baked_paths_res = Some(paths_res);
                            baked_stroke_paths = Some(paths);
                        }
                    }
                }
                let vector_stroke_path = if resized_vector_stroke_path.is_some() {
                    resized_vector_stroke_path
                } else if node.kind == NodeKind::Vector && baked_stroke_paths.is_none() {
                    if let Some(vec_data) = node
                        .vector
                        .as_ref()
                        .filter(|v| !v.stroke_path_commands.is_empty())
                    {
                        self.build_vector_path_for_node(
                            &vec_data.stroke_path_commands,
                            node.id.as_str(),
                        )
                        .and_then(|p| scale_vector_path_for_node(node, p, w, h))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if shape_path.is_some()
                    || baked_stroke_paths.is_some()
                    || vector_stroke_path.is_some()
                {
                    if let Some(path) = &shape_path {
                        let mixed_fill_paths: Option<Vec<(Path, FillRule)>> = if node.kind
                            == NodeKind::Vector
                            && let Some(vec_data) = node.vector.as_ref()
                            && !vec_data.path_winding_rules.is_empty()
                            && vec_data.path_winding_rules.len() == vec_data.path_commands.len()
                        {
                            let mut sub_paths = Vec::with_capacity(vec_data.path_commands.len());
                            for (cmd, rule) in vec_data
                                .path_commands
                                .iter()
                                .zip(vec_data.path_winding_rules.iter())
                            {
                                if let Some(p) = self
                                    .build_vector_path_for_node(
                                        std::slice::from_ref(cmd),
                                        node.id.as_str(),
                                    )
                                    .and_then(|p| scale_vector_path_for_node(node, p, w, h))
                                {
                                    sub_paths.push((p, fill_rule_from_str(rule)));
                                }
                            }
                            Some(sub_paths)
                        } else {
                            None
                        };
                        let inset_fill_path =
                            if !node.fills.is_empty() && mixed_fill_paths.is_none() {
                                inset_fill_path_for_opaque_inside_stroke(node, w, h)
                            } else {
                                None
                            };
                        let fill_path = inset_fill_path.as_ref().unwrap_or(path);
                        for fill in &node.fills {
                            if let Some(sub_paths) = &mixed_fill_paths {
                                for (sub_path, sub_rule) in sub_paths {
                                    self.dispatch_paint_fill(
                                        target,
                                        sub_path,
                                        *sub_rule,
                                        world_ts,
                                        w,
                                        h,
                                        clip_mask,
                                        fill,
                                        node.id.as_str(),
                                    )?;
                                }
                            } else {
                                self.dispatch_paint_fill(
                                    target,
                                    fill_path,
                                    fill_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    fill,
                                    node.id.as_str(),
                                )?;
                            }
                        }
                        if node.kind == NodeKind::Image && node.fills.is_empty() {
                            if let Some(asset_hash) = &node.image_asset {
                                self.ensure_image_decoded(asset_hash, node.id.as_str())?;
                                if self.decoded_images.contains_key(asset_hash) {
                                    let synthetic = Paint {
                                        visible: true,
                                        opacity: 1.0,
                                        blend_mode: BlendMode::Normal,
                                        kind: PaintKind::Image {
                                            asset_hash: asset_hash.clone(),
                                            scale_mode: crate::ir::ImageScaleMode::Fill,
                                            image_transform: None,
                                            scaling_factor: 1.0,
                                            filters: None,
                                        },
                                    };
                                    self.dispatch_paint_fill(
                                        target,
                                        path,
                                        fill_rule,
                                        world_ts,
                                        w,
                                        h,
                                        clip_mask,
                                        &synthetic,
                                        node.id.as_str(),
                                    )?;
                                }
                            } else {
                                self.emit_raster_diag(
                                    "MissingImageAsset",
                                    node.id.as_str(),
                                    "image node has no fills or image_asset".to_owned(),
                                );
                            }
                        }
                        self.apply_inner_shadows(
                            target, node, path, fill_rule, world_ts, clip_mask,
                        )?;
                    } else {
                        collect_node_paint_diagnostics(node, true, false, &mut self.diagnostics);
                    }
                    if let Some(baked) = &baked_stroke_paths {
                        for stroke in &node.strokes {
                            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                                continue;
                            }
                            for (sub_path, sub_rule) in baked {
                                self.dispatch_paint_fill(
                                    target,
                                    sub_path,
                                    *sub_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    &stroke.paint,
                                    node.id.as_str(),
                                )?;
                            }
                        }
                    } else if let Some(stroke_path) =
                        vector_stroke_path.as_ref().or(shape_path.as_ref())
                    {
                        let force_center = vector_stroke_path.is_some()
                            && !stroke_path
                                .segments()
                                .any(|s| matches!(s, PathSegment::Close));
                        for stroke in &node.strokes {
                            if force_center && stroke.align != StrokeAlign::Center {
                                let mut centered = stroke.clone();
                                centered.align = StrokeAlign::Center;
                                self.dispatch_paint_stroke(
                                    target,
                                    stroke_path,
                                    fill_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    node,
                                    &centered,
                                )?;
                            } else {
                                self.dispatch_paint_stroke(
                                    target,
                                    stroke_path,
                                    fill_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    node,
                                    stroke,
                                )?;
                            }
                        }
                    }
                } else {
                    collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                }
            }
        }

        if children.is_empty() {
            return Ok(());
        }
        let mut ordered_children = children.to_vec();
        if node
            .auto_layout
            .as_ref()
            .is_some_and(|al| al.reverse_z_index)
        {
            ordered_children.reverse();
        }

        let own_clip = if node.clips_content {
            let Some(path) = &shape_path else {
                return Ok(());
            };
            let (mut mask, res) = self.alloc_mask_evicting(target.width(), target.height())?;
            mask.fill_path(path, fill_rule, true, world_ts);
            if let Some(parent_mask) = clip_mask {
                intersect_mask_in_place(&mut mask, parent_mask);
            }
            Some((mask, res))
        } else {
            None
        };
        let active_clip = own_clip.as_ref().map_or(clip_mask, |(m, _)| Some(m));

        self.render_children_with_masks(
            target,
            &ordered_children,
            world_ts,
            Some(abs_origin),
            active_clip,
        )
    }

    fn decode_resized_vector_stroke_path(
        &mut self,
        node: &NodeRecord,
        source_id: &NodeId,
        net_idx: u32,
        w: f32,
        h: f32,
        scale_ts: Transform,
    ) -> DesignResult<Option<Path>> {
        let Some(preserved) = self.rasterizer.doc.preserved.as_deref() else {
            return Ok(None);
        };
        if !preserved.has_blob(net_idx) {
            return Ok(None);
        }
        let _ = self.ensure_wire_reader()?;
        let guid_opt = node
            .wire_guid
            .or_else(|| preserved.source_to_wire.get(&node.id).copied())
            .or_else(|| preserved.source_to_wire.get(source_id).copied())
            .filter(|guid| preserved.has_wire_node(*guid));

        let decode_once = |session: &Self| -> DesignResult<(Option<Path>, bool)> {
            let budget = &session.budget;
            let limits = &session.rasterizer.limits;
            let reader_schema = session
                .wire_reader
                .as_ref()
                .map(|(schema, reader)| (reader, schema.as_schema()));
            let mut sx = scale_ts.sx;
            let mut sy = scale_ts.sy;
            if let (Some(guid), Some((reader, schema))) = (guid_opt, reader_schema)
                && let Some((raw_nc, _nc_res)) = reader.decode_primary_node_change(
                    schema,
                    &preserved.wire_store,
                    guid,
                    budget,
                    limits,
                )?
                && let Some(norm) = raw_nc
                    .field("vectorData")
                    .and_then(|vd| vd.field("normalizedSize"))
            {
                if let Some(nx) = norm.field("x").and_then(crate::kiwi::KiwiValue::as_f32)
                    && nx.is_finite()
                    && nx > 0.0
                    && w > 0.0
                {
                    sx = w / nx;
                }
                if let Some(ny) = norm.field("y").and_then(crate::kiwi::KiwiValue::as_f32)
                    && ny.is_finite()
                    && ny > 0.0
                    && h > 0.0
                {
                    sy = h / ny;
                }
            }
            let reader_opt = reader_schema.map(|(r, _)| r);
            let Some((raw_bytes, blob_res)) = crate::kiwi::convert::resolve_preserved_blob_payload(
                reader_opt, preserved, net_idx, budget,
            )?
            else {
                return Ok((None, false));
            };
            let decoded = crate::kiwi::convert::decode_vector_network_blob_with_budget(
                raw_bytes.as_ref(),
                sx,
                sy,
                budget,
            )?;
            drop((raw_bytes, blob_res));
            let Some(net) = decoded else {
                return Ok((None, false));
            };
            let cmds: Vec<String> = if !net.stroke_paths.is_empty() {
                net.stroke_paths
            } else {
                net.fill_regions.into_iter().map(|(_, p)| p).collect()
            };
            Ok(build_vector_path_checked(&cmds))
        };

        let (path, truncated) = match decode_once(self) {
            Ok(val) => val,
            Err(DesignError::LimitExceeded { .. }) if !self.decoded_images.is_empty() => {
                self.evict_decoded_images_until(usize::MAX, None, None);
                decode_once(self)?
            }
            Err(err) => return Err(err),
        };
        if truncated {
            self.emit_raster_diag(
                "InvalidVectorPathTruncated",
                node.id.as_str(),
                "vector path command failed to parse and was truncated".to_owned(),
            );
        }
        if path.is_none() {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "ResizedVectorStrokeFallback".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: format!(
                    "vector network blob {net_idx} yielded no stroke path; falling back to baked stroke paths"
                ),
            });
        }
        Ok(path)
    }
}

// Inset rect fills inside opaque inside strokes to prevent SrcOver corner bleed.
fn inset_fill_path_for_opaque_inside_stroke(node: &NodeRecord, w: f32, h: f32) -> Option<Path> {
    if !matches!(
        node.kind,
        NodeKind::Frame
            | NodeKind::Rectangle
            | NodeKind::RoundedRectangle
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
    ) || !w.is_finite()
        || !h.is_finite()
    {
        return None;
    }
    let min_weight = node
        .strokes
        .iter()
        .filter(|stroke| {
            stroke.align == StrokeAlign::Inside
                && stroke.paint.visible
                && stroke.dash_pattern.is_empty()
                && matches!(
                    stroke.paint.blend_mode,
                    BlendMode::Normal | BlendMode::PassThrough
                )
                && matches!(
                    stroke.paint.kind,
                    PaintKind::Solid { color, .. } if color.a * stroke.paint.opacity >= 0.999
                )
        })
        .filter_map(|stroke| {
            let mw = match node.stroke_weights {
                Some(sw)
                    if sw.top.is_finite()
                        && sw.right.is_finite()
                        && sw.bottom.is_finite()
                        && sw.left.is_finite() =>
                {
                    sw.top.min(sw.right).min(sw.bottom).min(sw.left)
                }
                Some(_) => return None,
                None => stroke.weight,
            };
            (mw.is_finite() && mw >= 0.5).then_some(mw)
        })
        .fold(0.0_f32, f32::max);
    if min_weight < 0.5 {
        return None;
    }
    let inset = (min_weight * 0.5).min(0.5);
    if w <= 2.0 * inset || h <= 2.0 * inset {
        return None;
    }
    let r = node.corner_radii;
    let inset_radii = CornerRadii {
        top_left: (r.top_left - inset).max(0.0),
        top_right: (r.top_right - inset).max(0.0),
        bottom_right: (r.bottom_right - inset).max(0.0),
        bottom_left: (r.bottom_left - inset).max(0.0),
    };
    build_rounded_rect_path(
        w - 2.0 * inset,
        h - 2.0 * inset,
        inset_radii,
        node.corner_smoothing,
    )
    .and_then(|p| p.transform(Transform::from_translate(inset, inset)))
}
