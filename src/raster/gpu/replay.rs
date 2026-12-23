//! Replays a [`DisplayList`] on the GPU by dispatching every command to its lane.

use super::device::{GpuContext, PooledTexture, TexturePool};
use super::images::GpuImageCache;
use super::layer_bounds::LayerBounds;
use super::pipelines::GpuPipelines;
use super::readback::{readback_texture_rgba_async, wait_for_submitted_work_async};
use super::replay_draw::{self, BooleanStroke, DrawPaint, DrawState, PathStroke};
use super::replay_effects::{self, IsolatedLayer, LayerStack, MaskGroup, PassThroughLayer, Shadow};
use super::replay_state::{GpuReplayInputs, GpuReplaySession};
use super::replay_supersample::{
    ReplayAttempt, SupersamplePlan, downsample_2x, out_of_memory_diagnostic, plan_supersample,
    step_down_diagnostic,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, ColorRgba, FigmaRounding, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::push_diagnostic_dedup_into;
use crate::traits::AssetLookup;

#[path = "replay_helpers.rs"]
mod replay_helpers;

pub(super) use replay_helpers::{boolean_expr, path_data};
use replay_helpers::{check_source, clear_color, index_after_layer, malformed, subtree_end};

/// What to render: `viewport_ts` maps scene units to target pixels and `eff_scale` scales effects.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuReplayTarget {
    pub viewport_ts: Transform2D,
    pub eff_scale: f32,
    pub target_size: [u32; 2],
    /// Used instead of `DisplayList::background`, as on the CPU.
    pub background: Option<ColorRgba>,
    pub rounding: FigmaRounding,
}

/// Long-lived GPU state plus the request's assets and host budget; VRAM is charged to `ctx`.
pub struct GpuReplayResources<'a> {
    pub ctx: &'a GpuContext,
    pub pipes: &'a GpuPipelines,
    pub pool: &'a mut TexturePool,
    pub images: &'a mut GpuImageCache,
    pub assets: &'a dyn AssetLookup,
    pub budget: &'a RequestMemoryBudget,
}

/// One replay of one display list into its own root frame.
pub struct GpuDisplayListReplayer<'a, 'd> {
    session: GpuReplaySession<'a>,
    draw: DrawState,
    layers: LayerStack,
    dl: &'d DisplayList,
    derived_bounds: LayerBounds,
    open_subtrees: Vec<usize>,
}

impl<'a, 'd> GpuDisplayListReplayer<'a, 'd> {
    /// Opens the root frame, cleared to `background`.
    pub fn new(
        inputs: GpuReplayInputs<'a>,
        dl: &'d DisplayList,
        background: Option<ColorRgba>,
    ) -> DesignResult<Self> {
        let size = inputs.target_size;
        let mut session = GpuReplaySession::new(inputs)?;
        let (viewport_ts, eff_scale) = (session.viewport_ts, session.eff_scale);
        let derived_bounds = LayerBounds::derive(dl, viewport_ts, eff_scale, size, session.budget)?;
        session.push_target_frame(size, [0, 0], clear_color(background))?;
        Ok(Self {
            session,
            draw: DrawState::default(),
            layers: LayerStack::default(),
            dl,
            derived_bounds,
            open_subtrees: Vec::new(),
        })
    }

    /// Replays and submits the whole list; `downsample_to` is half the root size, if set.
    pub fn replay(mut self, downsample_to: Option<[u32; 2]>) -> DesignResult<PooledTexture> {
        let dl = self.dl;
        let mut idx = 0_usize;
        while let Some(cmd) = dl.commands.get(idx) {
            idx = self.dispatch(idx, cmd)?;
        }
        if !self.open_subtrees.is_empty() {
            return Err(malformed(idx, "subtree left open at the end of the list"));
        }
        let mut session = self.session;
        // Before resolving, because an open layer would leave its own frame on top.
        self.layers.finish()?;
        session.resolve_current_frame()?;
        // Drops the root's MSAA textures here, so that the downsample can reclaim them.
        let mut output = session.pop_target_frame()?.resolve_1x;
        if let Some(size) = downsample_to {
            output = downsample_2x(&mut session, &output, size)?;
        }
        session.finish()?;
        Ok(output)
    }

    /// Runs one command and returns the index of the next one.
    fn dispatch(&mut self, idx: usize, cmd: &PaintCmd) -> DesignResult<usize> {
        let dl = self.dl;
        let (session, draw, layers) = (&mut self.session, &mut self.draw, &mut self.layers);
        match cmd {
            PaintCmd::BeginSubtree { end_index, .. } => {
                self.open_subtrees.push(subtree_end(dl, idx, *end_index)?);
            }
            PaintCmd::EndSubtree => {
                if self.open_subtrees.pop() != Some(idx) {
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
                path_data(dl, *path)?;
                let paint = DrawPaint {
                    transform: *transform,
                    node_size: *node_size,
                    paint,
                    blend_mode: *blend_mode,
                    opacity: *opacity,
                };
                replay_draw::draw_fill_path(session, draw, dl, *path, *fill_rule, paint)?;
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
                path_data(dl, *path)?;
                let stroke = PathStroke {
                    path: *path,
                    fill_rule: *fill_rule,
                    stroke,
                };
                let paint = DrawPaint {
                    transform: *transform,
                    node_size: *node_size,
                    paint,
                    blend_mode: *blend_mode,
                    opacity: *opacity,
                };
                replay_draw::draw_stroke_path(session, draw, dl, idx, stroke, paint)?;
            }
            PaintCmd::PushClip {
                path,
                fill_rule,
                transform,
                inverted,
            } => {
                let outline = Some((*path, *fill_rule, *transform));
                draw.push_clip(session, dl, outline, *inverted)?;
            }
            PaintCmd::PopClip => draw.pop_clip(session)?,
            PaintCmd::PushIsolatedLayer {
                opacity,
                blend_mode,
                layer_blur_radius,
                bg_blurs,
                bounds_hint,
            } => {
                for spec in bg_blurs {
                    path_data(dl, spec.path)?;
                }
                let layer = IsolatedLayer {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    layer_blur_radius: *layer_blur_radius,
                    bg_blurs,
                    bounds_hint: bounds_hint.or_else(|| self.derived_bounds.get(idx)),
                    // Like the CPU, which has no derived bounds and so reports what such layers lack.
                    skip_off_canvas: bounds_hint.is_some(),
                    reach: self.derived_bounds.reach(idx),
                };
                if !replay_effects::push_isolated_layer(session, layers, layer)? {
                    return index_after_layer(dl, idx);
                }
            }
            PaintCmd::PopIsolatedLayer => {
                replay_effects::pop_isolated_layer(session, draw, layers, dl)?;
            }
            PaintCmd::PushPassThroughLayer {
                opacity,
                layer_blur_radius,
                max_bg_blur_radius,
                roi_scene_bounds,
            } => {
                let layer = PassThroughLayer {
                    opacity: *opacity,
                    layer_blur_radius: *layer_blur_radius,
                    max_bg_blur_radius: *max_bg_blur_radius,
                    roi_scene_bounds: *roi_scene_bounds,
                    reach: self.derived_bounds.reach(idx),
                };
                if !replay_effects::push_passthrough_layer(session, layers, layer)? {
                    return index_after_layer(dl, idx);
                }
            }
            PaintCmd::PopPassThroughLayer => {
                replay_effects::pop_passthrough_layer(session, layers)?;
            }
            PaintCmd::PushMaskGroup { kind, vector_mask } => {
                if let Some((path, ..)) = vector_mask {
                    path_data(dl, *path)?;
                }
                let group = MaskGroup {
                    kind: *kind,
                    vector_mask: *vector_mask,
                    reach: self.derived_bounds.reach(idx),
                };
                replay_effects::push_mask_group(session, draw, layers, dl, group)?;
            }
            PaintCmd::BeginMaskContent => replay_effects::begin_mask_content(session, layers)?,
            PaintCmd::PopMaskGroup => replay_effects::pop_mask_group(session, draw, layers)?,
            PaintCmd::BackgroundBlur { spec, opacity } => {
                path_data(dl, spec.path)?;
                replay_effects::apply_background_blur(session, draw, dl, spec, *opacity)?;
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
                check_source(dl, source)?;
                let shadow = Shadow {
                    source: *source,
                    color: *color,
                    offset: *offset,
                    radius: *radius,
                    spread: *spread,
                    blend_mode: *blend_mode,
                };
                replay_effects::draw_drop_shadow(session, draw, dl, shadow, *show_behind_node)?;
            }
            PaintCmd::InnerShadow {
                source,
                color,
                offset,
                radius,
                spread,
                blend_mode,
            } => {
                check_source(dl, source)?;
                let shadow = Shadow {
                    source: *source,
                    color: *color,
                    offset: *offset,
                    radius: *radius,
                    spread: *spread,
                    blend_mode: *blend_mode,
                };
                replay_effects::draw_inner_shadow(session, draw, dl, shadow)?;
            }
            PaintCmd::FillBoolean {
                bool_id,
                transform,
                node_size,
                paint,
                blend_mode,
                opacity,
            } => {
                boolean_expr(dl, *bool_id)?;
                let paint = DrawPaint {
                    transform: *transform,
                    node_size: *node_size,
                    paint,
                    blend_mode: *blend_mode,
                    opacity: *opacity,
                };
                replay_draw::draw_fill_boolean(session, draw, dl, idx, *bool_id, paint)?;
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
                boolean_expr(dl, *bool_id)?;
                let stroke = BooleanStroke {
                    weight: *weight,
                    align: *align,
                };
                let paint = DrawPaint {
                    transform: *transform,
                    node_size: *node_size,
                    paint,
                    blend_mode: *blend_mode,
                    opacity: *opacity,
                };
                replay_draw::draw_stroke_boolean(session, draw, dl, idx, *bool_id, stroke, paint)?;
            }
            PaintCmd::DrawSvgIcon {
                tinted_svg,
                transform,
                svg_size,
                node_size,
            } => {
                replay_draw::draw_svg_icon(
                    session, draw, tinted_svg, *transform, *svg_size, *node_size,
                )?;
            }
            PaintCmd::DrawInlineImage {
                image,
                transform,
                node_size,
                blend_mode,
                opacity,
            } => {
                replay_draw::draw_inline_image(
                    session,
                    draw,
                    image,
                    *transform,
                    *node_size,
                    *blend_mode,
                    *opacity,
                )?;
            }
        }
        Ok(idx + 1)
    }
}

fn replay_once(
    resources: &mut GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    attempt: ReplayAttempt,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<PooledTexture> {
    let (factor, ts) = (attempt.factor(), target.viewport_ts);
    let scale = factor as f32;
    let inputs = GpuReplayInputs {
        ctx: resources.ctx,
        pipes: resources.pipes,
        vram: resources.ctx.vram_budget(),
        pool: resources.pool,
        images: resources.images,
        assets: resources.assets,
        budget: resources.budget,
        diagnostics,
        viewport_ts: Transform2D {
            m00: ts.m00 * scale,
            m01: ts.m01 * scale,
            m02: ts.m02 * scale,
            m10: ts.m10 * scale,
            m11: ts.m11 * scale,
            m12: ts.m12 * scale,
        },
        eff_scale: target.eff_scale * scale,
        target_size: target.target_size.map(|side| side * factor),
    };
    let mut replayer = GpuDisplayListReplayer::new(inputs, dl, target.background)?;
    replayer.session.samples_per_px = scale;
    replayer.session.work.pyramid_large_blurs = attempt == ReplayAttempt::DoublePyramid;
    replayer.replay((factor == 2).then_some(target.target_size))
}

/// Renders into a premultiplied `Rgba8Unorm` texture of the target size, supersampled 2x where the
/// CPU would be, and adds the recorded and the replay diagnostics without duplicates.
///
/// A 2x frame over the texel cap is retried at 2x with pyramid blurs, and only then at 1x; one the
/// adapter has no memory for is retried at 1x.
pub async fn render_display_list_to_texture_async(
    mut resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<PooledTexture> {
    for recorded in &dl.diagnostics {
        push_diagnostic_dedup_into(diagnostics, recorded.clone());
    }
    let ctx = resources.ctx;
    let mut attempt = match plan_supersample(
        target.eff_scale,
        target.target_size,
        ctx.limits.max_texture_dimension_2d,
        ctx.vram_budget().limit_bytes(),
    ) {
        SupersamplePlan::Inactive => ReplayAttempt::Single,
        SupersamplePlan::Active => ReplayAttempt::DoubleExact,
        SupersamplePlan::Refused { limit, actual, max } => {
            let refused = step_down_diagnostic(ReplayAttempt::Single, limit, actual, max);
            push_diagnostic_dedup_into(diagnostics, refused);
            ReplayAttempt::Single
        }
    };
    let kept = diagnostics.len();
    loop {
        let failed = match replay_once(&mut resources, dl, target, attempt, diagnostics) {
            Err(error) if attempt != ReplayAttempt::Single => error,
            result => return result,
        };
        // Comes first, because a refused allocation can also surface as whatever failed after it.
        let stepped = if let Some(reason) = ctx.take_out_of_memory() {
            attempt = ReplayAttempt::Single;
            *resources.images = GpuImageCache::new(ctx);
            out_of_memory_diagnostic(&reason)
        } else if let DesignError::LimitExceeded { limit, actual, max } = failed {
            attempt = attempt.after_limit(limit, dl, target.eff_scale);
            step_down_diagnostic(attempt, limit, actual, max)
        } else {
            return Err(failed);
        };
        // Only what describes the frame that is finally returned may stay.
        diagnostics.truncate(kept);
        // Submissions in flight still hold host budget and VRAM that the retry needs.
        wait_for_submitted_work_async(ctx).await?;
        resources.pool.trim();
        push_diagnostic_dedup_into(diagnostics, stepped);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn render_display_list_to_texture(
    resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<PooledTexture> {
    futures_executor::block_on(render_display_list_to_texture_async(
        resources,
        dl,
        target,
        diagnostics,
    ))
}

/// Straight-alpha RGBA rows without padding; the reservation covers the returned bytes.
pub async fn render_display_list_to_rgba_async(
    resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let (ctx, budget, pool) = (resources.ctx, resources.budget, resources.pool);
    let resources = GpuReplayResources {
        pool: &mut *pool,
        ..resources
    };
    let texture = render_display_list_to_texture_async(resources, dl, target, diagnostics).await?;
    // Uploads and idle textures still in flight stay charged until their submission retires.
    wait_for_submitted_work_async(ctx).await?;
    // Idle textures stay charged and could leave no room for the staging buffer.
    pool.trim();
    let [width, height] = target.target_size;
    let vram = ctx.vram_budget();
    readback_texture_rgba_async(ctx, vram, budget, texture.texture(), width, height, true).await
}

#[cfg(not(target_arch = "wasm32"))]
pub fn render_display_list_to_rgba_blocking(
    resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    futures_executor::block_on(render_display_list_to_rgba_async(
        resources,
        dl,
        target,
        diagnostics,
    ))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "replay_tests.rs"]
pub(super) mod tests;
