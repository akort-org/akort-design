use tiny_skia::{
    BlendMode as SkiaBlendMode, FillRule, FilterQuality, Mask, MaskType, Path, Pixmap, PixmapPaint,
    Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BooleanOp, MaskKind, NodeId, NodeKind, NodeRecord, OccurrenceId,
    ResolvedView, StrokeAlign,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::limits::{MAX_AST_DEPTH, MAX_RENDER_EDGE, MAX_RENDER_PIXELS};

use super::geometry::{build_boolean_paint_rect_path, scale_vector_path_for_node};
use super::images::{collect_node_paint_diagnostics, emit_unsupported_paint_diagnostic};
use super::{
    MemoryReservation, RenderSession, RequestMemoryBudget, alloc_budgeted_mask,
    build_node_local_transform, build_node_path, build_vector_path, paint, resolve_fill_rule,
    resolve_occurrence_box,
};

impl<'a> RenderSession<'a> {
    pub(super) fn render_children_with_masks(
        &mut self,
        target: &mut Pixmap,
        ordered: &[(OccurrenceId, NodeId)],
        parent_ts: Transform,
        parent_origin: Option<(f32, f32)>,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let mut idx = 0;
        while idx < ordered.len() {
            let (ref child_occ, ref child_src) = ordered[idx];
            let Some(child_resolved) = resolve_occurrence(
                self.rasterizer.doc,
                self.rasterizer.resolved,
                child_occ,
                child_src,
            ) else {
                idx += 1;
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible {
                idx += 1;
                continue;
            }
            if is_active_sibling_mask(child_node) {
                let (mut sib_mask, _mask_res) = self.build_sibling_mask(
                    &child_resolved.occ_id,
                    &child_resolved.source_id,
                    child_node,
                    parent_ts,
                    parent_origin,
                    target.width(),
                    target.height(),
                )?;
                if let Some(parent_clip) = clip_mask {
                    intersect_mask_in_place(&mut sib_mask, parent_clip);
                }

                let (mut masked_group, _group_res) =
                    self.alloc_pixmap_evicting(target.width(), target.height())?;
                idx += 1;
                while idx < ordered.len() {
                    let (ref next_occ, ref next_src) = ordered[idx];
                    let next_is_mask = resolve_occurrence(
                        self.rasterizer.doc,
                        self.rasterizer.resolved,
                        next_occ,
                        next_src,
                    )
                    .is_some_and(|o| is_active_sibling_mask(&o.node));
                    if next_is_mask {
                        break;
                    }
                    self.render_occurrence(
                        &mut masked_group,
                        next_occ,
                        next_src,
                        parent_ts,
                        parent_origin,
                        None,
                        None,
                    )?;
                    idx += 1;
                }
                masked_group.apply_mask(&sib_mask);
                let pp = PixmapPaint {
                    opacity: 1.0,
                    blend_mode: SkiaBlendMode::SourceOver,
                    quality: FilterQuality::Nearest,
                };
                target.draw_pixmap(
                    0,
                    0,
                    masked_group.as_ref(),
                    &pp,
                    Transform::identity(),
                    None,
                );
                continue;
            }
            if child_node.opacity <= 0.0 {
                idx += 1;
                continue;
            }
            self.render_occurrence(
                target,
                child_occ,
                child_src,
                parent_ts,
                parent_origin,
                None,
                clip_mask,
            )?;
            idx += 1;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_sibling_mask(
        &mut self,
        mask_occ: &OccurrenceId,
        mask_src: &NodeId,
        mask_node: &NodeRecord,
        parent_ts: Transform,
        parent_origin: Option<(f32, f32)>,
        width: u32,
        height: u32,
    ) -> DesignResult<(Mask, MemoryReservation)> {
        let mask_kind = mask_node.mask_kind.unwrap_or(MaskKind::Alpha);
        if mask_kind == MaskKind::Vector {
            let (mut mask, res) = self.alloc_mask_evicting(width, height)?;
            let (abs_x, abs_y, w, h) = resolve_occurrence_box(
                self.rasterizer.resolved,
                mask_occ,
                mask_node,
                parent_origin,
            );
            let world_ts = self.resolve_occurrence_canvas_transform(
                mask_occ,
                mask_node,
                parent_ts,
                parent_origin,
                None,
                abs_x,
                abs_y,
                w,
                h,
            );
            if let Some(path) = build_node_path(mask_node, w, h)? {
                mask.fill_path(&path, resolve_fill_rule(mask_node), true, world_ts);
            }
            return Ok((mask, res));
        }

        let (mut mask_pix, _pix_res) = self.alloc_pixmap_evicting(width, height)?;
        self.render_occurrence(
            &mut mask_pix,
            mask_occ,
            mask_src,
            parent_ts,
            parent_origin,
            None,
            None,
        )?;
        let mask_type = match mask_kind {
            MaskKind::Luminance => MaskType::Luminance,
            MaskKind::Alpha | MaskKind::Vector => MaskType::Alpha,
        };
        let mask_bytes = (width as usize).saturating_mul(height as usize);
        let mask_res = self.try_reserve_evicting(mask_bytes)?;
        let mask = Mask::from_pixmap(mask_pix.as_ref(), mask_type);
        Ok((mask, mask_res))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_boolean_mask(
        &mut self,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        cw: u32,
        ch: u32,
    ) -> DesignResult<Option<(Mask, MemoryReservation)>> {
        if children.is_empty() {
            return Ok(None);
        }
        let op = node.boolean_op.unwrap_or(BooleanOp::Union);
        let (mut acc_mask, acc_res) = self.alloc_mask_evicting(cw, ch)?;
        let mut has_first = false;

        for (child_occ, child_src) in children {
            let Some(child_resolved) = resolve_occurrence(
                self.rasterizer.doc,
                self.rasterizer.resolved,
                child_occ,
                child_src,
            ) else {
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let (cx, cy, cw_node, ch_node) = resolve_occurrence_box(
                self.rasterizer.resolved,
                &child_resolved.occ_id,
                child_node,
                Some(abs_origin),
            );
            let child_ts = self.resolve_occurrence_canvas_transform(
                &child_resolved.occ_id,
                child_node,
                world_ts,
                Some(abs_origin),
                None,
                cx,
                cy,
                cw_node,
                ch_node,
            );

            let rhs_opt = if child_node.kind == NodeKind::BooleanOperation {
                self.build_boolean_mask(
                    child_node,
                    &child_resolved.children,
                    child_ts,
                    (cx, cy),
                    cw,
                    ch,
                )?
            } else {
                let Some(child_path) = build_node_path(child_node, cw_node, ch_node)? else {
                    continue;
                };
                let rule = resolve_fill_rule(child_node);
                let (mut m, r) = self.alloc_mask_evicting(cw, ch)?;
                m.fill_path(&child_path, rule, true, child_ts);
                Some((m, r))
            };
            let Some((rhs_mask, _rhs_res)) = rhs_opt else {
                continue;
            };

            if !has_first {
                acc_mask.data_mut().copy_from_slice(rhs_mask.data());
                has_first = true;
            } else {
                combine_boolean_masks_in_place(acc_mask.data_mut(), rhs_mask.data(), op);
            }
        }
        if !has_first {
            return Ok(None);
        }
        Ok(Some((acc_mask, acc_res)))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_boolean_operation(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let Some((raw_mask, _raw_res)) =
            self.build_boolean_mask(node, children, world_ts, abs_origin, cw, ch)?
        else {
            if let Some(path) = node
                .vector
                .as_ref()
                .and_then(|v| build_vector_path(&v.path_commands))
                .and_then(|p| scale_vector_path_for_node(node, p, w, h))
            {
                let fill_rule = resolve_fill_rule(node);
                self.apply_drop_shadows(target, node, &path, fill_rule, world_ts, clip_mask)?;
                for fill in &node.fills {
                    self.dispatch_paint_fill(
                        target,
                        &path,
                        fill_rule,
                        world_ts,
                        w,
                        h,
                        clip_mask,
                        fill,
                        node.id.as_str(),
                    )?;
                }
                self.apply_inner_shadows(target, node, &path, fill_rule, world_ts, clip_mask)?;
                for stroke in &node.strokes {
                    self.dispatch_paint_stroke(
                        target, &path, fill_rule, world_ts, w, h, clip_mask, node, stroke,
                    )?;
                }
            } else {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
            }
            return Ok(());
        };

        let Some(raw_bounds) = mask_nonzero_bounds(&raw_mask) else {
            collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
            return Ok(());
        };

        self.apply_drop_shadows_from_mask(target, node, &raw_mask, raw_bounds, clip_mask)?;

        let max_stroke_weight = node
            .strokes
            .iter()
            .filter(|s| {
                s.paint.visible && s.paint.opacity > 0.0 && s.weight.is_finite() && s.weight > 0.0
            })
            .map(|s| s.weight)
            .fold(0.0_f32, f32::max);
        let Some(paint_rect_path) = build_boolean_paint_rect_path(
            world_ts,
            w,
            h,
            raw_bounds,
            cw,
            ch,
            max_stroke_weight,
            self.scale,
        ) else {
            collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
            return Ok(());
        };

        if !node.fills.is_empty() {
            let clipped_fill = if let Some(parent_clip) = clip_mask {
                let (mut m, r) = self.alloc_mask_evicting(cw, ch)?;
                m.data_mut().copy_from_slice(raw_mask.data());
                intersect_mask_in_place(&mut m, parent_clip);
                Some((m, r))
            } else {
                None
            };
            let fill_clip = clipped_fill.as_ref().map_or(&raw_mask, |(m, _)| m);
            for fill in &node.fills {
                self.dispatch_paint_fill(
                    target,
                    &paint_rect_path,
                    FillRule::Winding,
                    world_ts,
                    w,
                    h,
                    Some(fill_clip),
                    fill,
                    node.id.as_str(),
                )?;
            }
        }

        self.apply_inner_shadows_from_mask(target, node, &raw_mask, raw_bounds, clip_mask)?;

        self.paint_boolean_strokes_from_mask(
            target,
            node,
            &raw_mask,
            raw_bounds,
            &paint_rect_path,
            world_ts,
            w,
            h,
            clip_mask,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_boolean_strokes_from_mask(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        raw_mask: &Mask,
        raw_bounds: (i32, i32, i32, i32),
        paint_rect_path: &Path,
        world_ts: Transform,
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let cw_usize = cw as usize;
        let max_edge_i64 = i64::from(MAX_RENDER_EDGE);
        let max_r = cw.max(ch).max(1) as i64;
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        for stroke in &node.strokes {
            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                continue;
            }
            if !stroke.weight.is_finite() || stroke.weight <= 0.0 {
                emit_unsupported_paint_diagnostic(
                    &stroke.paint,
                    node.id.as_str(),
                    false,
                    &mut self.diagnostics,
                );
                continue;
            }
            let w_px =
                (f64::from(stroke.weight) * f64::from(self.scale)).clamp(0.0, (max_r * 2) as f64);
            let (out_r, in_r) = match stroke.align {
                StrokeAlign::Inside => (0_i32, (w_px.round().clamp(1.0, max_r as f64)) as i32),
                StrokeAlign::Outside => ((w_px.round().clamp(1.0, max_r as f64)) as i32, 0_i32),
                StrokeAlign::Center => (
                    ((w_px * 0.5).ceil().clamp(1.0, max_r as f64)) as i32,
                    ((w_px * 0.5).floor().clamp(0.0, max_r as f64)) as i32,
                ),
            };
            let pad_i64 = i64::from(out_r.max(in_r)) + 1;
            let (mut buf_min_x, mut buf_max_x) = if (bx1_i - bx0_i) + 2 * pad_i64 > max_edge_i64 {
                ((bx0_i - pad_i64).max(0), (bx1_i + pad_i64).min(cw_i64))
            } else {
                (bx0_i - pad_i64, bx1_i + pad_i64)
            };
            let (mut buf_min_y, mut buf_max_y) = if (by1_i - by0_i) + 2 * pad_i64 > max_edge_i64 {
                ((by0_i - pad_i64).max(0), (by1_i + pad_i64).min(ch_i64))
            } else {
                (by0_i - pad_i64, by1_i + pad_i64)
            };
            if buf_min_x >= buf_max_x || buf_min_y >= buf_max_y {
                continue;
            }
            if ((buf_max_x - buf_min_x) as u64).saturating_mul((buf_max_y - buf_min_y) as u64)
                > MAX_RENDER_PIXELS
            {
                buf_min_x = (bx0_i - pad_i64).max(0);
                buf_max_x = (bx1_i + pad_i64).min(cw_i64);
                buf_min_y = (by0_i - pad_i64).max(0);
                buf_max_y = (by1_i + pad_i64).min(ch_i64);
            }
            if buf_min_x >= buf_max_x || buf_min_y >= buf_max_y {
                continue;
            }
            let bw = (buf_max_x - buf_min_x) as u32;
            let bh = (buf_max_y - buf_min_y) as u32;
            let bw_usize = bw as usize;
            let buf_bytes = bw_usize.saturating_mul(bh as usize);

            let base_res = self.try_reserve_evicting(buf_bytes)?;
            let mut base_buf = vec![0_u8; buf_bytes];
            {
                let raw_data = raw_mask.data();
                let y_start = (-buf_min_y).max(0);
                let y_end = (ch_i64 - buf_min_y).min(i64::from(bh));
                let x_start = (-buf_min_x).max(0);
                let x_end = (cw_i64 - buf_min_x).min(i64::from(bw));
                if x_start < x_end {
                    for dy in y_start..y_end {
                        let sy = (buf_min_y + dy) as usize;
                        let src_row = sy * cw_usize;
                        let dst_row = (dy as usize) * bw_usize;
                        let sx0 = (buf_min_x + x_start) as usize;
                        let sx1 = (buf_min_x + x_end) as usize;
                        let dx0 = x_start as usize;
                        let dx1 = x_end as usize;
                        base_buf[dst_row + dx0..dst_row + dx1]
                            .copy_from_slice(&raw_data[src_row + sx0..src_row + sx1]);
                    }
                }
            }

            let other_res = self.try_reserve_evicting(buf_bytes)?;
            let mut outer_buf = base_buf.clone();
            let mut inner_buf = base_buf;
            if out_r > 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(&mut outer_buf, bw, bh, out_r, budget)
                })?;
            }
            if in_r > 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(&mut inner_buf, bw, bh, -in_r, budget)
                })?;
            }

            let (mut stroke_mask, _sm_res) = self.alloc_mask_evicting(cw, ch)?;
            {
                let dst_data = stroke_mask.data_mut();
                let y_start = (-buf_min_y).max(0);
                let y_end = (ch_i64 - buf_min_y).min(i64::from(bh));
                let x_start = (-buf_min_x).max(0);
                let x_end = (cw_i64 - buf_min_x).min(i64::from(bw));
                for dy in y_start..y_end {
                    let ty = (buf_min_y + dy) as usize;
                    let dst_row = ty * cw_usize;
                    let src_row = (dy as usize) * bw_usize;
                    for dx in x_start..x_end {
                        let tx = (buf_min_x + dx) as usize;
                        let src_idx = src_row + dx as usize;
                        let o = u16::from(outer_buf[src_idx]);
                        let i = u16::from(inner_buf[src_idx]);
                        dst_data[dst_row + tx] = ((o * (255 - i) + 127) / 255) as u8;
                    }
                }
            }
            drop(outer_buf);
            drop(inner_buf);
            drop(other_res);
            drop(base_res);

            if let Some(parent_clip) = clip_mask {
                intersect_mask_in_place(&mut stroke_mask, parent_clip);
            }

            self.dispatch_paint_fill(
                target,
                paint_rect_path,
                FillRule::Winding,
                world_ts,
                w,
                h,
                Some(&stroke_mask),
                &stroke.paint,
                node.id.as_str(),
            )?;
        }
        Ok(())
    }
}

pub(super) fn mask_nonzero_bounds(mask: &Mask) -> Option<(i32, i32, i32, i32)> {
    let w = mask.width() as usize;
    let h = mask.height() as usize;
    let data = mask.data();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    let mut found = false;
    for y in 0..h {
        let row = &data[y * w..(y + 1) * w];
        for (x, &a) in row.iter().enumerate() {
            if a != 0 {
                if !found {
                    min_x = x;
                    max_x = x;
                    min_y = y;
                    max_y = y;
                    found = true;
                } else {
                    if x < min_x {
                        min_x = x;
                    }
                    if x > max_x {
                        max_x = x;
                    }
                    if y > max_y {
                        max_y = y;
                    }
                }
            }
        }
    }
    if !found {
        return None;
    }
    Some((
        min_x as i32,
        min_y as i32,
        (max_x + 1) as i32,
        (max_y + 1) as i32,
    ))
}

pub(super) fn intersect_mask_in_place(dst: &mut Mask, other: &Mask) {
    if dst.width() != other.width() || dst.height() != other.height() {
        return;
    }
    for (a, &b) in dst.data_mut().iter_mut().zip(other.data().iter()) {
        *a = ((u16::from(*a) * u16::from(b) + 127) / 255) as u8;
    }
}

pub(crate) fn is_active_sibling_mask(node: &NodeRecord) -> bool {
    node.visible && node.is_mask
}

fn combine_boolean_masks_in_place(acc: &mut [u8], rhs: &[u8], op: BooleanOp) {
    for (a, &b) in acc.iter_mut().zip(rhs.iter()) {
        let av = u16::from(*a);
        let bv = u16::from(b);
        *a = match op {
            BooleanOp::Union => (255 - ((255 - av) * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Subtract => ((av * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Intersect => ((av * bv + 127) / 255) as u8,
            BooleanOp::Exclude => ((av * (255 - bv) + bv * (255 - av) + 127) / 255).min(255) as u8,
        };
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_boolean_mask_into(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    world_ts: Transform,
    abs_origin: (f32, f32),
    cw: u32,
    ch: u32,
    budget: &RequestMemoryBudget,
    bool_depth: usize,
) -> DesignResult<Option<(Mask, MemoryReservation)>> {
    if bool_depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: bool_depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    if occ.children.is_empty() {
        return Ok(None);
    }
    let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);
    let (mut acc_mask, acc_res) = alloc_budgeted_mask(budget, cw, ch)?;
    let mut has_first = false;

    for (child_occ, child_src) in &occ.children {
        let Some(child_resolved) = resolve_occurrence(doc, resolved, child_occ, child_src) else {
            continue;
        };
        let child_node = child_resolved.node.as_ref();
        if !child_node.visible || child_node.opacity <= 0.0 {
            continue;
        }
        let (cx, cy, cw_node, ch_node) = resolve_occurrence_box(
            resolved,
            &child_resolved.occ_id,
            child_node,
            Some(abs_origin),
        );
        let local_ts = build_node_local_transform(
            cx - abs_origin.0,
            cy - abs_origin.1,
            cw_node,
            ch_node,
            child_node,
        );
        let child_ts = world_ts.pre_concat(local_ts);

        let rhs_opt = if child_node.kind == NodeKind::BooleanOperation {
            eval_boolean_mask_into(
                doc,
                resolved,
                &child_resolved,
                child_ts,
                (cx, cy),
                cw,
                ch,
                budget,
                bool_depth + 1,
            )?
        } else {
            let Some(child_path) = build_node_path(child_node, cw_node, ch_node)? else {
                continue;
            };
            let (mut m, r) = alloc_budgeted_mask(budget, cw, ch)?;
            m.fill_path(&child_path, resolve_fill_rule(child_node), true, child_ts);
            Some((m, r))
        };
        let Some((rhs_mask, _rhs_res)) = rhs_opt else {
            continue;
        };

        if !has_first {
            acc_mask.data_mut().copy_from_slice(rhs_mask.data());
            has_first = true;
        } else {
            combine_boolean_masks_in_place(acc_mask.data_mut(), rhs_mask.data(), op);
        }
    }

    if !has_first {
        return Ok(None);
    }
    Ok(Some((acc_mask, acc_res)))
}

pub(crate) type BooleanMaskCoverage = (u32, u32, Vec<u8>, MemoryReservation);

pub(crate) fn rasterize_boolean_mask_coverage(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    abs_origin: (f32, f32),
    bounds: (f32, f32, f32, f32),
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<BooleanMaskCoverage>> {
    let (bx, by, raw_bw, raw_bh) = bounds;
    let bw = raw_bw.max(1.0);
    let bh = raw_bh.max(1.0);
    let max_edge_f = MAX_RENDER_EDGE as f32;
    let mut scale = 1.0_f32;
    if bw.max(bh) > max_edge_f {
        scale = max_edge_f / bw.max(bh);
    }
    let mut px_w = (bw * scale).ceil().clamp(1.0, max_edge_f) as u32;
    let mut px_h = (bh * scale).ceil().clamp(1.0, max_edge_f) as u32;
    let total_px = u64::from(px_w) * u64::from(px_h);
    if total_px > MAX_RENDER_PIXELS {
        let down = ((MAX_RENDER_PIXELS as f64) / (total_px as f64)).sqrt() as f32;
        px_w = ((px_w as f32) * down).floor().clamp(1.0, max_edge_f) as u32;
        px_h = ((px_h as f32) * down).floor().clamp(1.0, max_edge_f) as u32;
    }

    let sx = (px_w as f32) / bw;
    let sy = (px_h as f32) / bh;
    let world_ts = Transform::from_scale(sx, sy).pre_translate(-bx, -by);
    let Some((mask, mask_res)) = eval_boolean_mask_into(
        doc, resolved, occ, world_ts, abs_origin, px_w, px_h, budget, 0,
    )?
    else {
        return Ok(None);
    };
    let data = mask.take();
    Ok(Some((px_w, px_h, data, mask_res)))
}
