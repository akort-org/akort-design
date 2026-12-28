use std::ops::Range;
use std::sync::Arc;

use tiny_skia::{Mask, Pixmap};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, StrokeAlign, Transform2D};
use crate::raster::coverage::Shape;
use crate::raster::display_list::{
    BooleanId, DisplayList, EffectSource, ExpandedStroke, PaintCmd, PathData, PathFillRule,
    ProgressiveBlurSpec, ResolvedPaint, StrokeAlignClip, StrokeSpec, TextureSpec,
    expand_stroke_path_for_scale,
};
use crate::raster::effects::{
    RoundRectCaster, layer_blur_px, progressive_blur_px, tent_fallback_diagnostic,
};
use crate::raster::exact::tent::TentKind;
use crate::raster::geometry::build_boolean_paint_rect_path;
use crate::raster::hairline::{hairline_coverage, hairline_opacity, hairline_outline};
use crate::raster::masks::intersect_mask_in_place;
use crate::raster::paint::is_custom_blend_mode;
use crate::raster::push_diagnostic_dedup_into;

use super::compositing::SurfaceStack;
use super::effects::{
    ShadowSource, ShadowSpec, TentEffect, fractional_effect_offset, is_unblurred,
};
use super::images::PaintGeometry;
use super::row_cull::index_after_group;
use super::{CachedStroke, CapturedMask, CpuReplayParams, CpuTinySkiaBackend, ReplayView};

#[path = "replay_helpers.rs"]
mod replay_helpers;

use replay_helpers::{
    is_outside_band, max_boolean_stroke_weight, resolve_bg_blur, subtree_end, with_shadow_reach,
};
pub(super) use replay_helpers::{malformed, path_data, shape};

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

#[derive(Clone, Copy)]
enum EffectLayer {
    Textured(TextureSpec),
    Progressive(ProgressiveBlurSpec),
    Blur(f32),
}

impl CpuTinySkiaBackend<'_> {
    pub(super) fn replay_commands<'d>(
        &mut self,
        dl: &'d DisplayList,
        target: &mut Pixmap,
        params: CpuReplayParams,
        memo: &mut super::TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        let root_view = ReplayView::new(params.viewport_ts, dl);
        let surfaces = SurfaceStack::new(target, root_view, false);
        self.replay_onto(dl, 0..dl.commands.len(), surfaces, params, memo)
    }

    pub(super) fn replay_mask_prefix<'d>(
        &mut self,
        dl: &'d DisplayList,
        prefix_end: usize,
        target: &mut Pixmap,
        params: CpuReplayParams,
        memo: &mut super::TextureSourceMemo<'d>,
    ) -> DesignResult<Option<CapturedMask>> {
        if prefix_end == 0
            || !matches!(
                dl.commands.get(prefix_end - 1),
                Some(PaintCmd::BeginMaskContent)
            )
        {
            return Err(malformed(
                prefix_end.saturating_sub(1),
                "mask prefix must end at BeginMaskContent",
            ));
        }
        let root_view = ReplayView::new(params.viewport_ts, dl);
        let surfaces = SurfaceStack::new(target, root_view, false);
        let mut captured = None;
        self.replay_onto_inner::<true>(dl, 0..prefix_end, surfaces, params, memo, &mut captured)?;
        Ok(captured)
    }

    /// Draws the commands `range`, which close all that they open, over `target`, which lies at `view`; `is_in_blur` if they are the content of a blurred layer.
    pub(super) fn replay_part<'d>(
        &mut self,
        dl: &'d DisplayList,
        range: Range<usize>,
        target: &mut Pixmap,
        view: ReplayView,
        is_in_blur: bool,
        memo: &mut super::TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        let params = self.params_at(view);
        let surfaces = SurfaceStack::new(target, view, is_in_blur);
        self.replay_onto(dl, range, surfaces, params, memo)
    }

    /// Draws all of a list into a picture, cut by a box if there is one.
    pub(super) fn replay_in_box(
        &mut self,
        list: &DisplayList,
        cut: Option<&(PathData, Transform2D)>,
        picture: &mut Pixmap,
        view: ReplayView,
    ) -> DesignResult<()> {
        let height = picture.height();
        self.show_rows_of(list, view, height);
        let mut surfaces = SurfaceStack::new(picture, view, false);
        if let Some((path, transform)) = cut {
            let shape = Shape {
                outline: path.into(),
                fill_rule: PathFillRule::NonZero,
                place: view.place(*transform),
            };
            self.push_clip(&mut surfaces, shape, false)?;
        }
        surfaces.close_outer_clips();
        let params = self.params_at(view);
        let mut memo = super::TextureSourceMemo::new(list);
        self.replay_onto(list, 0..list.commands.len(), surfaces, params, &mut memo)
    }

    fn params_at(&self, view: ReplayView) -> CpuReplayParams {
        CpuReplayParams {
            viewport_ts: view.viewport_ts,
            eff_scale: self.eff_scale,
            passes: self.passes,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        }
    }

    /// Draws an underlay over `target`, which lies at `view`.
    pub(super) fn replay_underlay(
        &mut self,
        underlay: &DisplayList,
        target: &mut Pixmap,
        view: ReplayView,
    ) -> DesignResult<()> {
        // Their keys are the indices of the commands and Booleans of one list.
        let strokes = std::mem::take(&mut self.stroke_cache);
        let stroke_bytes = std::mem::take(&mut self.stroke_cache_bytes);
        let boolean = self.boolean_cache.take();
        let mut memo = super::TextureSourceMemo::new(underlay);
        let result = self.replay_part(
            underlay,
            0..underlay.commands.len(),
            target,
            view,
            false,
            &mut memo,
        );
        (self.stroke_cache, self.stroke_cache_bytes) = (strokes, stroke_bytes);
        self.boolean_cache = boolean;
        result
    }

    fn replay_onto<'d>(
        &mut self,
        dl: &'d DisplayList,
        range: Range<usize>,
        surfaces: SurfaceStack<'_>,
        params: CpuReplayParams,
        memo: &mut super::TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        let mut ignored = None;
        self.replay_onto_inner::<false>(dl, range, surfaces, params, memo, &mut ignored)
    }

    fn replay_onto_inner<'d, const CAPTURE_MASK: bool>(
        &mut self,
        dl: &'d DisplayList,
        range: Range<usize>,
        mut surfaces: SurfaceStack<'_>,
        params: CpuReplayParams,
        memo: &mut super::TextureSourceMemo<'d>,
        captured: &mut Option<CapturedMask>,
    ) -> DesignResult<()> {
        let params = with_shadow_reach(dl, params, self.look.kernel);
        let mut open_subtrees: Vec<usize> = Vec::new();
        let mut idx = range.start;
        while let Some(cmd) = dl.commands.get(idx).filter(|_| idx < range.end) {
            let mut next = idx + 1;
            let view = surfaces.view();
            if let Some(after) = self.replay_glyph_run(dl, &mut surfaces, idx)? {
                idx = after;
                continue;
            }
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
                PaintCmd::FillPath { .. } => {
                    let (target, clip) = surfaces.target_and_clip();
                    self.replay_fill(dl, target, clip, view, idx)?;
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
                    let base = (base, *fill_rule);
                    self.replay_stroke(dl, &mut surfaces, idx, base, stroke, cmd_paint)?;
                }
                PaintCmd::PushClip {
                    path,
                    fill_rule,
                    transform,
                    inverted,
                } => {
                    let clip = shape(dl, view, *path, *fill_rule, *transform)?;
                    self.push_clip(&mut surfaces, clip, *inverted)?;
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
                    for (slot, spec) in bg_blurs.iter().enumerate() {
                        let prog = dl.progressive_bg_blur(idx, slot);
                        resolved.extend(resolve_bg_blur(dl, view, spec, prog)?);
                    }
                    let prog = dl.progressive_layer_blur(idx);
                    let tex = dl.texture_layer(idx);
                    let tex_reach =
                        tex.map_or(0, |spec| spec.output_reach_px(view.canvas_viewport()));
                    let pushed = self.push_isolated_layer(
                        &mut surfaces,
                        (idx, *opacity),
                        *blend_mode,
                        (*layer_blur_radius, prog, tex_reach),
                        resolved,
                        *bounds_hint,
                    )?;
                    let effect = if let Some(spec) = tex {
                        Some(EffectLayer::Textured(spec))
                    } else if let Some(spec) = prog
                        .filter(|s| progressive_blur_px(self.look.kernel, *s, self.eff_scale) > 0)
                    {
                        Some(EffectLayer::Progressive(spec))
                    } else {
                        layer_blur_radius
                            .filter(|r| layer_blur_px(self.look.kernel, *r, self.eff_scale) > 0)
                            .map(EffectLayer::Blur)
                    };
                    if !pushed {
                        next = index_after_group(dl, idx)?;
                    } else if let Some(effect) = effect {
                        let end = index_after_group(dl, idx)?;
                        let layer_view = surfaces.view();
                        let (layer, _) = surfaces.target_and_clip();
                        if !CAPTURE_MASK || end <= range.end {
                            next = end - 1;
                            match effect {
                                EffectLayer::Textured(spec) => self.draw_textured_layer(
                                    dl,
                                    idx,
                                    idx + 1..next,
                                    layer,
                                    layer_view,
                                    spec,
                                    *bounds_hint,
                                    memo,
                                )?,
                                EffectLayer::Progressive(spec) => self
                                    .draw_progressive_blurred_layer(
                                        dl,
                                        idx + 1..next,
                                        layer,
                                        layer_view,
                                        spec,
                                        memo,
                                    )?,
                                EffectLayer::Blur(radius) => self.draw_blurred_layer(
                                    dl,
                                    idx + 1..next,
                                    layer,
                                    layer_view,
                                    radius,
                                    memo,
                                )?,
                            }
                        } else {
                            // Capture mask inside effect layers on the same isolated surface ordinary replay uses.
                            let in_blur = !matches!(effect, EffectLayer::Textured(_));
                            return self.replay_onto_inner::<true>(
                                dl,
                                idx + 1..range.end,
                                SurfaceStack::new(layer, layer_view, in_blur),
                                self.params_at(layer_view),
                                memo,
                                captured,
                            );
                        }
                    }
                }
                PaintCmd::PopIsolatedLayer => self.pop_isolated_layer(dl, &mut surfaces)?,
                PaintCmd::PushPassThroughLayer {
                    opacity,
                    roi_scene_bounds,
                } => {
                    let pushed =
                        self.push_pass_through_layer(&mut surfaces, *opacity, *roi_scene_bounds)?;
                    if !pushed {
                        next = index_after_group(dl, idx)?;
                    }
                }
                PaintCmd::PopPassThroughLayer => self.pop_pass_through_layer(&mut surfaces)?,
                PaintCmd::PushMaskGroup { kind, vector_mask } => {
                    let vector = match vector_mask {
                        Some((path, rule, ts)) => Some(shape(dl, view, *path, *rule, *ts)?),
                        None => None,
                    };
                    self.push_mask_group(&mut surfaces, *kind, vector)?;
                }
                PaintCmd::BeginMaskContent => {
                    if CAPTURE_MASK && idx + 1 == range.end {
                        let (mask, res) = self.finish_mask_source(&mut surfaces)?;
                        let (ox, oy) = surfaces.view().roi_offset;
                        *captured = Some(CapturedMask {
                            mask,
                            origin: (ox as i32, oy as i32),
                            _res: res,
                        });
                        return Ok(());
                    }
                    self.begin_mask_content(&mut surfaces)?;
                }
                PaintCmd::PopMaskGroup => self.pop_mask_group(&mut surfaces)?,
                PaintCmd::BackgroundBlur { spec, opacity } => {
                    let prog = dl.progressive_bg_blur(idx, 0);
                    if let Some(blur) = resolve_bg_blur(dl, view, spec, prog)? {
                        let in_layer = surfaces.has_altering_layer();
                        self.apply_background_blur(
                            dl,
                            &mut surfaces,
                            &blur,
                            *opacity,
                            (idx, in_layer),
                        )?;
                    }
                }
                PaintCmd::Glass { spec, opacity } => {
                    self.apply_glass(dl, &mut surfaces, spec, *opacity, idx)?;
                }
                PaintCmd::ApplyNoise { spec } => {
                    let (target, _) = surfaces.target_and_clip();
                    self.apply_noise(target, view, spec)?;
                }
                PaintCmd::DropShadow {
                    source,
                    color,
                    offset,
                    radius,
                    spread,
                    show_behind_node,
                    blend_mode,
                    is_layered,
                } => {
                    let spec = ShadowSpec {
                        color: *color,
                        offset: *offset,
                        radius: *radius,
                        spread: *spread,
                        blend_mode: *blend_mode,
                        is_layered: *is_layered,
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
                        is_layered: false,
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
                        (view.place(*transform), ts),
                        *node_size,
                        *blend_mode,
                        *opacity,
                    )?;
                }
            }
            idx = next;
        }
        if CAPTURE_MASK {
            return Ok(());
        }
        if !open_subtrees.is_empty() {
            return Err(malformed(idx, "subtree left open at the end of the list"));
        }
        surfaces.finish()
    }

    /// Draws the `FillPath` at `idx`.
    pub(super) fn replay_fill(
        &mut self,
        dl: &DisplayList,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        view: ReplayView,
        idx: usize,
    ) -> DesignResult<()> {
        let Some(PaintCmd::FillPath {
            path,
            fill_rule,
            transform,
            node_size,
            paint,
            blend_mode,
            opacity,
        }) = dl.commands.get(idx)
        else {
            return Err(malformed(idx, "expected a fill"));
        };
        let is_sharp_rect = dl.is_sharp_rect(*path, *node_size);
        let cut_bounds = (!is_sharp_rect && dl.is_in_its_node(*path, *node_size))
            .then(|| dl.path(*path).map(|p| p.bounds))
            .flatten();
        let geom = PaintGeometry {
            shape: shape(dl, view, *path, *fill_rule, *transform)?,
            is_sharp_rect,
            cut_bounds,
            place: view.place(*transform),
            transform: view.canvas_ts(*transform),
            node_size: *node_size,
            rows: self.surface_rows(view, target.height()),
        };
        self.dispatch_paint_fill(dl, target, clip, geom, paint, *blend_mode, *opacity)
    }

    fn replay_stroke(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        idx: usize,
        (base, base_rule): (&PathData, PathFillRule),
        stroke: &StrokeSpec,
        cmd: CmdPaint<'_>,
    ) -> DesignResult<()> {
        if cmd.opacity <= 0.0 || base.is_empty() {
            return Ok(());
        }
        // An image that cannot be drawn is reported even when the stroke has no outline.
        self.report_unusable_image(cmd.paint)?;
        let ts = surfaces.view().canvas_ts(cmd.transform);
        let is_shaded = matches!(
            cmd.paint,
            ResolvedPaint::Solid(_)
                | ResolvedPaint::Constant(_)
                | ResolvedPaint::LinearGradient { .. }
                | ResolvedPaint::RadialGradient { .. }
        );
        if stroke.svg_hairline_compat
            && is_shaded
            && !is_custom_blend_mode(cmd.blend_mode)
            && let Some(coverage) = hairline_coverage(stroke.weight, ts)
        {
            return self.replay_hairline(dl, surfaces, base, (stroke, coverage), cmd);
        }
        let (sx, sy) = ts.get_scale();
        let res_scale = sx.max(sy).max(1.0);
        let Some(expanded) = self.expanded_stroke(idx, base, cmd.node_size, stroke, res_scale)?
        else {
            return Ok(());
        };
        let ink = expanded.stroke_path.bounds;
        if expanded.arrow_caps_path.is_none()
            && !matches!(cmd.paint, ResolvedPaint::Image { .. })
            && self.draws_no_visible_row(surfaces.view(), ink, ts, 0.0)
        {
            return Ok(());
        }
        let place = surfaces.view().place(cmd.transform);
        let geom = PaintGeometry {
            shape: Shape {
                outline: (&expanded.stroke_path).into(),
                fill_rule: expanded.fill_rule,
                place,
            },
            is_sharp_rect: false,
            cut_bounds: None,
            place,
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
                let (cw, ch) = surfaces.size();
                let (mut align_mask, _res) = self.alloc_mask_evicting(cw, ch)?;
                let base = Shape {
                    outline: base.into(),
                    fill_rule: base_rule,
                    place,
                };
                base.fill_mask(&mut align_mask, self.passes, geom.rows)?;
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
                shape: Shape {
                    outline: arrow_path.into(),
                    fill_rule: PathFillRule::NonZero,
                    place,
                },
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

    /// Draws a line of an SVG icon that is at most one pixel wide.
    fn replay_hairline(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        base: &PathData,
        (stroke, coverage): (&StrokeSpec, f32),
        cmd: CmdPaint<'_>,
    ) -> DesignResult<()> {
        let view = surfaces.view();
        let place = view.place(cmd.transform);
        let outline = self.run_with_eviction_retry(|budget| {
            hairline_outline(base, stroke, place.to_skia(), budget)
        })?;
        let Some((outline, _res)) = outline else {
            return Ok(());
        };
        let geom = PaintGeometry {
            shape: Shape {
                outline: (&outline).into(),
                fill_rule: PathFillRule::NonZero,
                place: place.of_canvas_paths(),
            },
            is_sharp_rect: false,
            cut_bounds: None,
            place,
            transform: view.canvas_ts(cmd.transform),
            node_size: cmd.node_size,
            rows: self.surface_rows(view, surfaces.size().1),
        };
        let opacity = cmd.opacity.min(1.0) * hairline_opacity(coverage, cmd.blend_mode);
        let (target, clip) = surfaces.target_and_clip();
        self.dispatch_paint_fill(dl, target, clip, geom, cmd.paint, cmd.blend_mode, opacity)
    }

    fn expanded_stroke(
        &mut self,
        idx: usize,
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
        let entry = expanded.map(|exp| {
            Arc::new(CachedStroke {
                stroke_path: exp.stroke_path,
                fill_rule: exp.fill_rule,
                align_clip: exp.align_clip,
                arrow_caps_path: exp.arrow_caps_path,
                _res: res,
            })
        });
        if bytes <= STROKE_CACHE_CAP_BYTES {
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
        let (path, spread_path, fill_rule, transform) = match source {
            EffectSource::Path {
                path,
                fill_rule,
                transform,
            }
            | EffectSource::RoundRect {
                path,
                fill_rule,
                transform,
                ..
            } => (path, None, fill_rule, transform),
            EffectSource::SpreadPath {
                path,
                spread_path,
                fill_rule,
                transform,
            } => (path, Some(spread_path), fill_rule, transform),
            EffectSource::Boolean(id) => {
                let size = surfaces.size();
                let Some(coverage) = self.boolean_coverage(dl, id, view, size)? else {
                    return Ok(());
                };
                let src = ShadowSource::Boolean(&coverage);
                if self.replay_raster_shadow(dl, surfaces, source, src, spec, kind)? {
                    return Ok(());
                }
                if !is_unblurred(spec, self.eff_scale) {
                    return self.apply_shadow(surfaces, [src; 2], spec, kind);
                }
                // Nothing but its edges tells how far it moves.
                let offset = spec
                    .offset
                    .map(|v| fractional_effect_offset(v, self.eff_scale));
                let moved = self.moved_boolean_coverage(dl, id, (view, offset), size)?;
                let Some(moved) = moved else {
                    return Ok(());
                };
                let spec = ShadowSpec {
                    offset: [0.0; 2],
                    ..spec
                };
                let sources = [ShadowSource::Boolean(&moved), src];
                return self.apply_shadow(surfaces, sources, spec, kind);
            }
        };
        let own = shape(dl, view, path, fill_rule, transform)?;
        if own.outline.is_empty() {
            return Ok(());
        }
        let cast = match spread_path {
            Some(id) if path_data(dl, id)?.is_empty() => {
                let message = format!("spread path {} is empty", id.0);
                return Err(DesignError::Internal(message));
            }
            Some(id) => shape(dl, view, id, fill_rule, transform)?,
            None => own,
        };
        let spec = ShadowSpec {
            spread: source.kernel_spread(spec.spread),
            ..spec
        };
        let sources = [cast, own].map(ShadowSource::Path);
        if let EffectSource::RoundRect {
            rect,
            radius,
            is_circle,
            ..
        } = source
        {
            let caster = RoundRectCaster {
                rect,
                radius,
                transform,
                is_circle,
            };
            if self.replay_tent_shadow(surfaces, caster, sources[1], spec, kind)? {
                return Ok(());
            }
        }
        if self.replay_raster_shadow(dl, surfaces, source, sources[1], spec, kind)? {
            return Ok(());
        }
        self.apply_shadow(surfaces, sources, spec, kind)
    }

    /// False for a shadow with hard edges.
    fn replay_raster_shadow(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        source: EffectSource,
        own: ShadowSource<'_>,
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<bool> {
        let own = match kind {
            ShadowKind::Drop { show_behind_node } => ((!show_behind_node).then_some(own), false),
            ShadowKind::Inner => (Some(own), true),
        };
        let view = surfaces.view();
        let place = (view, self.surface_rows(view, surfaces.size().1));
        let surface = surfaces.target_and_clip();
        self.apply_raster_shadow(dl, surface, source, own, spec, place)
    }

    /// False if the shadow has no closed form after all and must be drawn from its path.
    fn replay_tent_shadow(
        &mut self,
        surfaces: &mut SurfaceStack<'_>,
        caster: RoundRectCaster,
        own: ShadowSource<'_>,
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<bool> {
        if self.look.is_gaussian() && spec.radius > 0.0 {
            return Ok(false);
        }
        let view = surfaces.view();
        let frame = view.frame;
        let (tent_kind, own) = match kind {
            ShadowKind::Drop { show_behind_node } => {
                (TentKind::Drop, (!show_behind_node).then_some(own))
            }
            ShadowKind::Inner => (TentKind::Inner, Some(own)),
        };
        match TentEffect::new(tent_kind, caster, spec, (view, frame, self.eff_scale)) {
            Ok(effect) => {
                let rows = self.surface_rows(view, surfaces.size().1);
                let (target, clip) = surfaces.target_and_clip();
                self.apply_tent_shadow(target, clip, own, effect, spec, rows)?;
                Ok(true)
            }
            Err(reason) => {
                push_diagnostic_dedup_into(&mut self.diagnostics, tent_fallback_diagnostic(reason));
                Ok(false)
            }
        }
    }

    fn apply_shadow(
        &mut self,
        surfaces: &mut SurfaceStack<'_>,
        sources: [ShadowSource<'_>; 2],
        spec: ShadowSpec,
        kind: ShadowKind,
    ) -> DesignResult<()> {
        let rows = self.surface_rows(surfaces.view(), surfaces.size().1);
        let (target, clip) = surfaces.target_and_clip();
        match kind {
            ShadowKind::Drop { show_behind_node } => {
                self.apply_drop_shadow(target, clip, sources, spec, show_behind_node, rows)
            }
            ShadowKind::Inner => self.apply_inner_shadow(target, clip, sources, spec, rows),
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
        let rect_path = PathData::from_tiny_skia_path(&rect_path);
        let geom = PaintGeometry {
            shape: Shape {
                outline: (&rect_path).into(),
                fill_rule: PathFillRule::NonZero,
                place: view.place(cmd.transform),
            },
            is_sharp_rect: false,
            cut_bounds: None,
            place: view.place(cmd.transform),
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
}
