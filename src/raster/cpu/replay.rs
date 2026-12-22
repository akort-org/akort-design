use std::sync::Arc;

use tiny_skia::{
    FillRule, Mask, Paint as SkiaPaint, PathStroker, Pixmap, Point, Shader, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, GradientStop, StrokeAlign, Transform2D};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS, MemoryReservation};
use crate::raster::display_list::{
    BgBlurSpec, BooleanId, DisplayList, EffectSource, ExpandedStroke, PaintCmd, PathData, PathId,
    ResolvedPaint, StrokeAlignClip, StrokeSpec, build_skia_stroke_from_spec,
    expand_stroke_path_for_scale,
};
use crate::raster::geometry::build_boolean_paint_rect_path;
use crate::raster::masks::intersect_mask_in_place;
use crate::raster::paint::{
    build_linear_gradient_shader, build_radial_gradient_shader, color_to_skia, dash_path_budgeted,
    dilate_or_erode_alpha, is_custom_blend_mode, map_blend_mode,
};

use super::compositing::SurfaceStack;
use super::effects::{ResolvedBgBlur, ShadowSource, ShadowSpec};
use super::images::PaintGeometry;
use super::row_cull::{fill_mask_rows, index_after_group};
use super::{BooleanCoverage, CachedStroke, CpuReplayParams, CpuTinySkiaBackend, ReplayView};

const STROKE_CACHE_CAP_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
struct CmdPaint<'c> {
    transform: Transform2D,
    node_size: [f32; 2],
    paint: &'c ResolvedPaint,
    blend_mode: BlendMode,
    opacity: f32,
}

#[derive(Clone, Copy)]
enum ShadowKind {
    Drop { show_behind_node: bool },
    Inner,
}

impl CpuTinySkiaBackend<'_> {
    pub(super) fn replay_commands(
        &mut self,
        dl: &DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
    ) -> DesignResult<()> {
        let root_view = ReplayView {
            viewport_ts: params.viewport_ts,
            roi_offset: (0.0, 0.0),
        };
        let mut surfaces = SurfaceStack::new(target, root_view);
        let mut open_subtrees: Vec<usize> = Vec::new();
        let mut idx = 0_usize;
        while let Some(cmd) = dl.commands.get(idx) {
            let mut next = idx + 1;
            let view = surfaces.view();
            if let Some(after) = self.index_after_hidden(dl, idx, view)? {
                idx = after;
                continue;
            }
            match cmd {
                PaintCmd::BeginSubtree {
                    cull_bounds,
                    end_index,
                } => {
                    let end = subtree_end(dl, idx, *end_index)?;
                    let culled = params.band_cull_active
                        && !surfaces.has_active_clip()
                        && cull_bounds
                            .is_some_and(|b| is_outside_band(b, view, params, surfaces.size().1));
                    if culled {
                        next = end + 1;
                    } else {
                        open_subtrees.push(end);
                    }
                }
                PaintCmd::EndSubtree => {
                    if open_subtrees.pop() != Some(idx) {
                        return Err(malformed(idx, "EndSubtree does not close the open subtree"));
                    }
                }
                PaintCmd::FillPath {
                    path,
                    fill_rule,
                    transform,
                    node_size,
                    paint,
                    blend_mode,
                    opacity,
                } => {
                    if let Some(skia_path) = path_data(dl, *path)?.to_tiny_skia_path() {
                        let geom = PaintGeometry {
                            path: &skia_path,
                            fill_rule: fill_rule.to_skia(),
                            transform: view.canvas_ts(*transform),
                            node_size: *node_size,
                            rows: self.surface_rows(view, surfaces.size().1),
                        };
                        let (target, clip) = surfaces.target_and_clip();
                        self.dispatch_paint_fill(
                            dl,
                            target,
                            clip,
                            geom,
                            paint,
                            *blend_mode,
                            *opacity,
                        )?;
                    }
                }
                PaintCmd::StrokePath {
                    path,
                    fill_rule,
                    transform,
                    node_size,
                    stroke,
                    paint,
                    blend_mode,
                    opacity,
                } => {
                    let base = path_data(dl, *path)?;
                    let cmd_paint = CmdPaint {
                        transform: *transform,
                        node_size: *node_size,
                        paint,
                        blend_mode: *blend_mode,
                        opacity: *opacity,
                    };
                    let cache_key = (idx, params.band_cull_active);
                    let base = (base, fill_rule.to_skia());
                    self.replay_stroke(dl, &mut surfaces, cache_key, base, stroke, cmd_paint)?;
                }
                PaintCmd::PushClip {
                    path,
                    fill_rule,
                    transform,
                    inverted,
                } => {
                    let clip_path = path_data(dl, *path)?.to_tiny_skia_path();
                    self.push_clip(
                        &mut surfaces,
                        clip_path.as_ref(),
                        fill_rule.to_skia(),
                        view.canvas_ts(*transform),
                        *inverted,
                    )?;
                }
                PaintCmd::PopClip => surfaces.pop_clip()?,
                PaintCmd::PushIsolatedLayer {
                    opacity,
                    blend_mode,
                    layer_blur_radius,
                    bg_blurs,
                    bounds_hint,
                } => {
                    let mut resolved = Vec::with_capacity(bg_blurs.len());
                    for spec in bg_blurs {
                        resolved.extend(resolve_bg_blur(dl, view, spec)?);
                    }
                    let pushed = self.push_isolated_layer(
                        &mut surfaces,
                        *opacity,
                        *blend_mode,
                        *layer_blur_radius,
                        resolved,
                        *bounds_hint,
                    )?;
                    if !pushed {
                        next = index_after_group(dl, idx)?;
                    }
                }
                PaintCmd::PopIsolatedLayer => self.pop_isolated_layer(&mut surfaces)?,
                PaintCmd::PushPassThroughLayer {
                    opacity,
                    layer_blur_radius,
                    max_bg_blur_radius,
                    roi_scene_bounds,
                } => {
                    let pushed = self.push_pass_through_layer(
                        &mut surfaces,
                        *opacity,
                        *layer_blur_radius,
                        *max_bg_blur_radius,
                        *roi_scene_bounds,
                    )?;
                    if !pushed {
                        next = index_after_group(dl, idx)?;
                    }
                }
                PaintCmd::PopPassThroughLayer => self.pop_pass_through_layer(&mut surfaces)?,
                PaintCmd::PushMaskGroup { kind, vector_mask } => {
                    let vector = match vector_mask {
                        Some((path, rule, ts)) => path_data(dl, *path)?
                            .to_tiny_skia_path()
                            .map(|p| (p, rule.to_skia(), view.canvas_ts(*ts))),
                        None => None,
                    };
                    let vector_ref = vector.as_ref().map(|(p, rule, ts)| (p, *rule, *ts));
                    self.push_mask_group(&mut surfaces, *kind, vector_ref)?;
                }
                PaintCmd::BeginMaskContent => self.begin_mask_content(&mut surfaces)?,
                PaintCmd::PopMaskGroup => self.pop_mask_group(&mut surfaces)?,
                PaintCmd::BackgroundBlur { spec, opacity } => {
                    if let Some(blur) = resolve_bg_blur(dl, view, spec)? {
                        let (target, clip) = surfaces.target_and_clip();
                        self.apply_background_blur(
                            target,
                            clip,
                            &blur.path,
                            blur.fill_rule,
                            blur.transform,
                            blur.radius,
                            *opacity,
                        )?;
                    }
                }
                PaintCmd::DropShadow {
                    source,
                    color,
                    offset,
                    radius,
                    spread,
                    show_behind_node,
                    blend_mode,
                } => {
                    let spec = ShadowSpec {
                        color: *color,
                        offset: *offset,
                        radius: *radius,
                        spread: *spread,
                        blend_mode: *blend_mode,
                    };
                    let kind = ShadowKind::Drop {
                        show_behind_node: *show_behind_node,
                    };
                    self.replay_shadow(dl, &mut surfaces, *source, spec, kind)?;
                }
                PaintCmd::InnerShadow {
                    source,
                    color,
                    offset,
                    radius,
                    spread,
                    blend_mode,
                } => {
                    let spec = ShadowSpec {
                        color: *color,
                        offset: *offset,
                        radius: *radius,
                        spread: *spread,
                        blend_mode: *blend_mode,
                    };
                    self.replay_shadow(dl, &mut surfaces, *source, spec, ShadowKind::Inner)?;
                }
                PaintCmd::FillBoolean {
                    bool_id,
                    transform,
                    node_size,
                    paint,
                    blend_mode,
                    opacity,
                } => {
                    let cmd_paint = CmdPaint {
                        transform: *transform,
                        node_size: *node_size,
                        paint,
                        blend_mode: *blend_mode,
                        opacity: *opacity,
                    };
                    self.replay_boolean(dl, &mut surfaces, idx, *bool_id, None, cmd_paint)?;
                }
                PaintCmd::StrokeBoolean {
                    bool_id,
                    transform,
                    node_size,
                    weight,
                    align,
                    paint,
                    blend_mode,
                    opacity,
                } => {
                    let cmd_paint = CmdPaint {
                        transform: *transform,
                        node_size: *node_size,
                        paint,
                        blend_mode: *blend_mode,
                        opacity: *opacity,
                    };
                    let stroke = Some((*weight, *align));
                    self.replay_boolean(dl, &mut surfaces, idx, *bool_id, stroke, cmd_paint)?;
                }
                PaintCmd::DrawSvgIcon {
                    tinted_svg,
                    transform,
                    svg_size,
                    node_size,
                } => {
                    let ts = view.canvas_ts(*transform);
                    let (target, clip) = surfaces.target_and_clip();
                    self.draw_svg_icon(target, clip, tinted_svg, ts, *svg_size, *node_size)?;
                }
                PaintCmd::DrawInlineImage {
                    image,
                    transform,
                    node_size,
                    blend_mode,
                    opacity,
                } => {
                    let ts = view.canvas_ts(*transform);
                    let (target, clip) = surfaces.target_and_clip();
                    self.draw_inline_image(
                        target,
                        clip,
                        image,
                        ts,
                        *node_size,
                        *blend_mode,
                        *opacity,
                    )?;
                }
            }
            idx = next;
        }
        if !open_subtrees.is_empty() {
            return Err(malformed(idx, "subtree left open at the end of the list"));
        }
        surfaces.finish()
    }

    fn replay_stroke(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        (idx, retain): (usize, bool),
        (base, base_rule): (&PathData, FillRule),
        stroke: &StrokeSpec,
        cmd: CmdPaint<'_>,
    ) -> DesignResult<()> {
        if cmd.opacity <= 0.0 || base.is_empty() {
            return Ok(());
        }
        // Legacy decodes before stroking, so decode diagnostics survive an empty stroke outline.
        if let ResolvedPaint::Image {
            asset_hash,
            node_id,
            ..
        } = cmd.paint
        {
            self.ensure_image_decoded(asset_hash, node_id)?;
        }
        let ts = surfaces.view().canvas_ts(cmd.transform);
        if stroke.svg_hairline_compat
            && is_tiny_skia_hairline(stroke.weight, ts)
            && !is_custom_blend_mode(cmd.blend_mode)
            && self.try_replay_svg_hairline_stroke(dl, surfaces, base, stroke, cmd, ts)?
        {
            return Ok(());
        }
        let (sx, sy) = ts.get_scale();
        let res_scale = sx.max(sy).max(1.0);
        let Some(expanded) =
            self.expanded_stroke((idx, retain), base, cmd.node_size, stroke, res_scale)?
        else {
            return Ok(());
        };
        let b = expanded.stroke_path.bounds();
        let ink = [b.left(), b.top(), b.right(), b.bottom()];
        if expanded.arrow_caps_path.is_none()
            && !matches!(cmd.paint, ResolvedPaint::Image { .. })
            && self.draws_no_visible_row(surfaces.view(), ink, ts, 0.0)
        {
            return Ok(());
        }
        let geom = PaintGeometry {
            path: &expanded.stroke_path,
            fill_rule: expanded.fill_rule,
            transform: ts,
            node_size: cmd.node_size,
            rows: self.surface_rows(surfaces.view(), surfaces.size().1),
        };
        match expanded.align_clip {
            StrokeAlignClip::None => {
                let (target, clip) = surfaces.target_and_clip();
                self.dispatch_paint_fill(
                    dl,
                    target,
                    clip,
                    geom,
                    cmd.paint,
                    cmd.blend_mode,
                    cmd.opacity,
                )?;
            }
            StrokeAlignClip::Inside | StrokeAlignClip::Outside => {
                let Some(base_path) = base.to_tiny_skia_path() else {
                    return Ok(());
                };
                let (cw, ch) = surfaces.size();
                let (mut align_mask, _res) = self.alloc_mask_evicting(cw, ch)?;
                fill_mask_rows(&mut align_mask, &base_path, base_rule, ts, geom.rows);
                if expanded.align_clip == StrokeAlignClip::Outside {
                    align_mask.invert();
                }
                let (target, clip) = surfaces.target_and_clip();
                if let Some(existing) = clip {
                    intersect_mask_in_place(&mut align_mask, existing);
                }
                self.dispatch_paint_fill(
                    dl,
                    target,
                    Some(&align_mask),
                    geom,
                    cmd.paint,
                    cmd.blend_mode,
                    cmd.opacity,
                )?;
            }
        }
        if let Some(arrow_path) = expanded.arrow_caps_path.as_ref() {
            let arrow_geom = PaintGeometry {
                path: arrow_path,
                fill_rule: FillRule::Winding,
                ..geom
            };
            let (target, clip) = surfaces.target_and_clip();
            self.dispatch_paint_fill(
                dl,
                target,
                clip,
                arrow_geom,
                cmd.paint,
                cmd.blend_mode,
                cmd.opacity,
            )?;
        }
        Ok(())
    }

    fn try_replay_svg_hairline_stroke(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        base: &PathData,
        stroke: &StrokeSpec,
        cmd: CmdPaint<'_>,
        ts: Transform,
    ) -> DesignResult<bool> {
        let shader = match cmd.paint {
            ResolvedPaint::Solid(color) => Shader::SolidColor(color_to_skia(*color, cmd.opacity)),
            ResolvedPaint::LinearGradient { stops, transform } => {
                let ir_stops: Vec<GradientStop> = dl
                    .stops(*stops)
                    .iter()
                    .map(|s| GradientStop {
                        position: s.position,
                        color: s.color,
                        token_ref: None,
                    })
                    .collect();
                let Some(s) = build_linear_gradient_shader(
                    &ir_stops,
                    *transform,
                    cmd.node_size[0],
                    cmd.node_size[1],
                    cmd.opacity,
                ) else {
                    return Ok(true);
                };
                s
            }
            ResolvedPaint::RadialGradient { stops, transform } => {
                let ir_stops: Vec<GradientStop> = dl
                    .stops(*stops)
                    .iter()
                    .map(|s| GradientStop {
                        position: s.position,
                        color: s.color,
                        token_ref: None,
                    })
                    .collect();
                let Some(s) = build_radial_gradient_shader(
                    &ir_stops,
                    *transform,
                    cmd.node_size[0],
                    cmd.node_size[1],
                    cmd.opacity,
                ) else {
                    return Ok(true);
                };
                s
            }
            _ => return Ok(false),
        };
        let Some(skia_path) = base.to_tiny_skia_path() else {
            return Ok(true);
        };
        let mut skia_stroke = build_skia_stroke_from_spec(stroke, stroke.weight);
        let dashed_guard = if let Some(dash) = skia_stroke.dash.take() {
            let res_scale = PathStroker::compute_resolution_scale(&ts);
            let Some((dashed_path, dash_res, _)) = self.run_with_eviction_retry(|budget| {
                dash_path_budgeted(&skia_path, &stroke.dash_pattern, &dash, res_scale, budget)
            })?
            else {
                return Ok(true);
            };
            Some((dashed_path, dash_res))
        } else {
            None
        };
        let draw_path = dashed_guard
            .as_ref()
            .map_or(&skia_path, |(dashed_path, _)| dashed_path);
        skia_stroke.width = stroke.weight.max(0.0);
        let paint = SkiaPaint {
            shader,
            blend_mode: map_blend_mode(cmd.blend_mode),
            anti_alias: true,
            force_hq_pipeline: false,
            ..SkiaPaint::default()
        };
        let (target, clip) = surfaces.target_and_clip();
        target.stroke_path(draw_path, &paint, &skia_stroke, ts, clip);
        drop(dashed_guard);
        Ok(true)
    }

    fn expanded_stroke(
        &mut self,
        (idx, retain): (usize, bool),
        base: &PathData,
        node_size: [f32; 2],
        stroke: &StrokeSpec,
        res_scale: f32,
    ) -> DesignResult<Option<Arc<CachedStroke>>> {
        let key = (idx, res_scale.to_bits());
        if let Some(hit) = self.stroke_cache.get(&key) {
            return Ok(hit.clone());
        }
        let expanded = self.run_with_eviction_retry(|budget| {
            expand_stroke_path_for_scale(base, node_size, stroke, res_scale, budget)
        })?;
        let bytes = expanded.as_ref().map_or(0, ExpandedStroke::estimated_bytes);
        let res = self.try_reserve_evicting(bytes)?;
        let entry = expanded.and_then(|exp| {
            let arrow_caps_path = exp.arrow_caps_path.as_ref();
            Some(Arc::new(CachedStroke {
                stroke_path: exp.stroke_path.to_tiny_skia_path()?,
                fill_rule: exp.fill_rule.to_skia(),
                align_clip: exp.align_clip,
                arrow_caps_path: arrow_caps_path.and_then(PathData::to_tiny_skia_path),
                _res: res,
            }))
        });
        if retain && bytes <= STROKE_CACHE_CAP_BYTES {
            if self.stroke_cache_bytes.saturating_add(bytes) > STROKE_CACHE_CAP_BYTES {
                self.clear_stroke_cache();
            }
            self.stroke_cache.insert(key, entry.clone());
            self.stroke_cache_bytes = self.stroke_cache_bytes.saturating_add(bytes);
        }
        Ok(entry)
    }

    fn replay_shadow(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        source: EffectSource,
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<()> {
        let view = surfaces.view();
        match source {
            EffectSource::Path {
                path,
                fill_rule,
                transform,
            } => {
                let Some(skia_path) = path_data(dl, path)?.to_tiny_skia_path() else {
                    return Ok(());
                };
                let src = ShadowSource::Path {
                    path: &skia_path,
                    fill_rule: fill_rule.to_skia(),
                    transform: view.canvas_ts(transform),
                };
                self.apply_shadow(surfaces, src, spec, kind)
            }
            EffectSource::Boolean(id) => {
                let size = surfaces.size();
                let Some(coverage) = self.boolean_coverage(dl, id, view, size)? else {
                    return Ok(());
                };
                self.apply_shadow(surfaces, ShadowSource::Boolean(&coverage), spec, kind)
            }
        }
    }

    fn apply_shadow(
        &mut self,
        surfaces: &mut SurfaceStack<'_>,
        source: ShadowSource<'_>,
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<()> {
        let rows = self.surface_rows(surfaces.view(), surfaces.size().1);
        let (target, clip) = surfaces.target_and_clip();
        match kind {
            ShadowKind::Drop { show_behind_node } => {
                self.apply_drop_shadow(target, clip, source, spec, show_behind_node, rows)
            }
            ShadowKind::Inner => self.apply_inner_shadow(target, clip, source, spec, rows),
        }
    }

    fn replay_boolean(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        idx: usize,
        id: BooleanId,
        stroke: Option<(f32, StrokeAlign)>,
        cmd: CmdPaint<'_>,
    ) -> DesignResult<()> {
        if cmd.opacity <= 0.0 || stroke.is_some_and(|(w, _)| !w.is_finite() || w <= 0.0) {
            return Ok(());
        }
        let (view, (cw, ch)) = (surfaces.view(), surfaces.size());
        let Some(coverage) = self.boolean_coverage(dl, id, view, (cw, ch))? else {
            return Ok(());
        };
        let Some(raw_bounds) = coverage.bounds else {
            return Ok(());
        };
        let ts = view.canvas_ts(cmd.transform);
        let [w, h] = cmd.node_size;
        let max_weight = max_boolean_stroke_weight(&dl.commands, idx, id);
        let Some(rect_path) =
            build_boolean_paint_rect_path(ts, w, h, raw_bounds, cw, ch, max_weight, self.eff_scale)
        else {
            return Ok(());
        };
        let geom = PaintGeometry {
            path: &rect_path,
            fill_rule: FillRule::Winding,
            transform: ts,
            node_size: cmd.node_size,
            rows: self.surface_rows(view, ch),
        };
        let owned_mask = match stroke {
            Some((weight, align)) => {
                let Some(mask) = self.boolean_stroke_mask(&coverage, raw_bounds, weight, align)?
                else {
                    return Ok(());
                };
                Some(mask)
            }
            None if surfaces.has_active_clip() => {
                let (mut mask, res) = self.alloc_mask_evicting(cw, ch)?;
                mask.data_mut().copy_from_slice(coverage.mask.data());
                Some((mask, res))
            }
            None => None,
        };
        let (target, clip) = surfaces.target_and_clip();
        let clipped = owned_mask.map(|(mut mask, res)| {
            if let Some(parent_clip) = clip {
                intersect_mask_in_place(&mut mask, parent_clip);
            }
            (mask, res)
        });
        let paint_mask = clipped.as_ref().map_or(&coverage.mask, |(m, _)| m);
        self.dispatch_paint_fill(
            dl,
            target,
            Some(paint_mask),
            geom,
            cmd.paint,
            cmd.blend_mode,
            cmd.opacity,
        )
    }

    fn boolean_stroke_mask(
        &mut self,
        coverage: &BooleanCoverage,
        raw_bounds: (i32, i32, i32, i32),
        weight: f32,
        align: StrokeAlign,
    ) -> DesignResult<Option<(Mask, MemoryReservation)>> {
        let (cw, ch) = (coverage.mask.width(), coverage.mask.height());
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

        let w_px = (f64::from(weight) * f64::from(self.eff_scale)).clamp(0.0, (max_r * 2) as f64);
        let (out_r, in_r) = match align {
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
            return Ok(None);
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
            return Ok(None);
        }
        let bw = (buf_max_x - buf_min_x) as u32;
        let bh = (buf_max_y - buf_min_y) as u32;
        let bw_usize = bw as usize;
        let buf_bytes = bw_usize.saturating_mul(bh as usize);
        let y_start = (-buf_min_y).max(0);
        let y_end = (ch_i64 - buf_min_y).min(i64::from(bh));
        let x_start = (-buf_min_x).max(0);
        let x_end = (cw_i64 - buf_min_x).min(i64::from(bw));

        let _base_res = self.try_reserve_evicting(buf_bytes)?;
        let mut base_buf = vec![0_u8; buf_bytes];
        if x_start < x_end {
            let raw_data = coverage.mask.data();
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

        let _other_res = self.try_reserve_evicting(buf_bytes)?;
        let mut outer_buf = base_buf.clone();
        let mut inner_buf = base_buf;
        if out_r > 0 {
            self.run_with_eviction_retry(|budget| {
                dilate_or_erode_alpha(&mut outer_buf, bw, bh, out_r, budget)
            })?;
        }
        if in_r > 0 {
            self.run_with_eviction_retry(|budget| {
                dilate_or_erode_alpha(&mut inner_buf, bw, bh, -in_r, budget)
            })?;
        }

        let (mut stroke_mask, mask_res) = self.alloc_mask_evicting(cw, ch)?;
        let dst_data = stroke_mask.data_mut();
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
        Ok(Some((stroke_mask, mask_res)))
    }
}

pub(super) fn malformed(idx: usize, what: &str) -> DesignError {
    DesignError::Internal(format!("malformed display list at command {idx}: {what}"))
}

fn path_data(dl: &DisplayList, id: PathId) -> DesignResult<&PathData> {
    dl.path(id)
        .ok_or_else(|| DesignError::Internal(format!("display list has no path {}", id.0)))
}

fn resolve_bg_blur(
    dl: &DisplayList,
    view: ReplayView,
    spec: &BgBlurSpec,
) -> DesignResult<Option<ResolvedBgBlur>> {
    let path = path_data(dl, spec.path)?.to_tiny_skia_path();
    Ok(path.map(|path| ResolvedBgBlur {
        path,
        fill_rule: spec.fill_rule.to_skia(),
        transform: view.canvas_ts(spec.transform),
        radius: spec.radius,
    }))
}

fn subtree_end(dl: &DisplayList, idx: usize, end_index: u32) -> DesignResult<usize> {
    usize::try_from(end_index)
        .ok()
        .filter(|&end| end > idx && matches!(dl.commands.get(end), Some(PaintCmd::EndSubtree)))
        .ok_or_else(|| malformed(idx, "BeginSubtree has no valid end_index"))
}

fn is_outside_band(
    [x0, y0, x1, y1]: [f32; 4],
    view: ReplayView,
    params: CpuReplayParams,
    target_height: u32,
) -> bool {
    let ts = view.canvas_ts(Transform2D::identity());
    let corners = [
        Point::from_xy(x0, y0),
        Point::from_xy(x1, y0),
        Point::from_xy(x1, y1),
        Point::from_xy(x0, y1),
    ];
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for mut pt in corners {
        ts.map_point(&mut pt);
        if !pt.y.is_finite() {
            return false;
        }
        min_y = min_y.min(pt.y);
        max_y = max_y.max(pt.y);
    }
    let pad_px = (64.0 * params.eff_scale).max(params.band_cull_pad_px);
    if !pad_px.is_finite() {
        return false;
    }
    (max_y + pad_px) < 0.0 || (min_y - pad_px) > target_height as f32
}

fn boolean_cmd_id(cmd: &PaintCmd) -> Option<BooleanId> {
    match cmd {
        PaintCmd::FillBoolean { bool_id, .. } | PaintCmd::StrokeBoolean { bool_id, .. } => {
            Some(*bool_id)
        }
        PaintCmd::DropShadow {
            source: EffectSource::Boolean(id),
            ..
        }
        | PaintCmd::InnerShadow {
            source: EffectSource::Boolean(id),
            ..
        } => Some(*id),
        _ => None,
    }
}

/// Legacy sizes one paint rect per boolean node from its widest visible stroke.
fn max_boolean_stroke_weight(commands: &[PaintCmd], idx: usize, id: BooleanId) -> f32 {
    let same_boolean = |cmd: &&PaintCmd| boolean_cmd_id(cmd) == Some(id);
    let (before, after) = commands.split_at(idx);
    before
        .iter()
        .rev()
        .take_while(same_boolean)
        .chain(after.iter().take_while(same_boolean))
        .filter_map(|cmd| match cmd {
            PaintCmd::StrokeBoolean {
                weight, opacity, ..
            } if *opacity > 0.0 && weight.is_finite() && *weight > 0.0 => Some(*weight),
            _ => None,
        })
        .fold(0.0_f32, f32::max)
}

/// Exact match to `tiny_skia::PixmapMut::stroke_path` hairline switch (`painter.rs:544-579`).
fn is_tiny_skia_hairline(width: f32, mut ts: Transform) -> bool {
    if !width.is_finite() || width < 0.0 {
        return false;
    }
    if width == 0.0 {
        return true;
    }
    let fast_len = |p: Point| {
        let (mut x, mut y) = (p.x.abs(), p.y.abs());
        if x < y {
            std::mem::swap(&mut x, &mut y);
        }
        x + y * 0.5
    };
    ts.tx = 0.0;
    ts.ty = 0.0;
    let mut pts = [Point::from_xy(width, 0.0), Point::from_xy(0.0, width)];
    ts.map_points(&mut pts);
    fast_len(pts[0]) <= 1.0 && fast_len(pts[1]) <= 1.0
}
