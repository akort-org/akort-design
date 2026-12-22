//! Replays a [`DisplayList`] on the GPU by dispatching every command to its lane.

use std::sync::Arc;

use super::device::{GpuContext, PooledTexture, TexturePool};
use super::images::GpuImageCache;
use super::layer_bounds::LayerBounds;
use super::pipelines::GpuPipelines;
use super::readback::{readback_texture_rgba_async, wait_for_submitted_work_async};
use super::replay_draw::{self, BooleanStroke, DrawPaint, DrawState, PathStroke};
use super::replay_effects::{self, IsolatedLayer, LayerStack, MaskGroup, PassThroughLayer, Shadow};
use super::replay_state::{GpuReplayInputs, GpuReplaySession};
use super::replay_supersample::{
    ReplayAttempt, SupersamplePlan, downsample_2x, plan_supersample, step_down_diagnostic,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, ColorRgba, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayList, EffectSource, PaintCmd, PathData, PathId,
};
use crate::raster::paint::color_to_skia;
use crate::raster::push_diagnostic_dedup_into;
use crate::traits::AssetLookup;

/// What to render: `viewport_ts` maps scene units to target pixels and `eff_scale` scales effects.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuReplayTarget {
    pub viewport_ts: Transform2D,
    pub eff_scale: f32,
    pub target_size: [u32; 2],
    /// Used instead of `DisplayList::background`, as on the CPU.
    pub background: Option<ColorRgba>,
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

pub(super) fn path_data(dl: &DisplayList, id: PathId) -> DesignResult<&PathData> {
    dl.path(id)
        .ok_or_else(|| DesignError::Internal(format!("display list has no path {}", id.0)))
}

pub(super) fn boolean_expr(dl: &DisplayList, id: BooleanId) -> DesignResult<&BooleanExpr> {
    dl.boolean(id).ok_or_else(|| {
        DesignError::Internal(format!("display list has no boolean expression {}", id.0))
    })
}

fn check_source(dl: &DisplayList, source: &EffectSource) -> DesignResult<()> {
    match source {
        EffectSource::Path { path, .. } => path_data(dl, *path).map(|_| ()),
        EffectSource::Boolean(id) => boolean_expr(dl, *id).map(|_| ()),
    }
}

fn malformed(idx: usize, what: &str) -> DesignError {
    DesignError::Internal(format!("malformed display list at command {idx}: {what}"))
}

fn subtree_end(dl: &DisplayList, idx: usize, end_index: u32) -> DesignResult<usize> {
    usize::try_from(end_index)
        .ok()
        .filter(|&end| end > idx && matches!(dl.commands.get(end), Some(PaintCmd::EndSubtree)))
        .ok_or_else(|| malformed(idx, "BeginSubtree has no valid end_index"))
}

/// Index just past the pop that matches the layer push at `push_idx`.
fn index_after_layer(dl: &DisplayList, push_idx: usize) -> DesignResult<usize> {
    let isolated = matches!(
        dl.commands.get(push_idx),
        Some(PaintCmd::PushIsolatedLayer { .. })
    );
    let mut depth = 0_usize;
    for (idx, cmd) in dl.commands.iter().enumerate().skip(push_idx) {
        match cmd {
            PaintCmd::PushIsolatedLayer { .. } if isolated => depth += 1,
            PaintCmd::PushPassThroughLayer { .. } if !isolated => depth += 1,
            PaintCmd::PopIsolatedLayer if isolated => depth -= 1,
            PaintCmd::PopPassThroughLayer if !isolated => depth -= 1,
            _ => continue,
        }
        if depth == 0 {
            return Ok(idx + 1);
        }
    }
    Err(malformed(push_idx, "layer push is never popped"))
}

/// The premultiplied bytes that `Pixmap::fill` writes on the CPU, as a clear value.
fn clear_color(background: Option<ColorRgba>) -> wgpu::Color {
    let color = background.map_or(tiny_skia::Color::TRANSPARENT, |bg| color_to_skia(bg, 1.0));
    let c = color.premultiply().to_color_u8();
    let [r, g, b, a] =
        [c.red(), c.green(), c.blue(), c.alpha()].map(|byte| f64::from(byte) / 255.0);
    wgpu::Color { r, g, b, a }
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
                let canvas_ts = session.canvas_ts(*transform)?;
                let flat = session.flatten(path_data(dl, *path)?, *fill_rule, &canvas_ts)?;
                session.push_clip(Arc::new(flat), *inverted)?;
            }
            PaintCmd::PopClip => session.pop_clip()?,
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
                };
                replay_effects::push_mask_group(session, draw, layers, dl, group)?;
            }
            PaintCmd::BeginMaskContent => replay_effects::begin_mask_content(session, layers)?,
            PaintCmd::PopMaskGroup => replay_effects::pop_mask_group(session, layers)?,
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
    replayer.session.work.pyramid_large_blurs = attempt == ReplayAttempt::DoublePyramid;
    replayer.replay((factor == 2).then_some(target.target_size))
}

/// Renders into a premultiplied `Rgba8Unorm` texture of the target size, supersampled 2x where the
/// CPU would be, and adds the recorded and the replay diagnostics without duplicates.
///
/// A 2x frame over the texel cap is retried at 2x with pyramid blurs, and only then at 1x.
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
        match replay_once(&mut resources, dl, target, attempt, diagnostics) {
            Err(DesignError::LimitExceeded { limit, actual, max })
                if attempt != ReplayAttempt::Single =>
            {
                // Only what describes the frame that is finally returned may stay.
                diagnostics.truncate(kept);
                // Submissions in flight still hold host budget and VRAM that the retry needs.
                wait_for_submitted_work_async(ctx).await?;
                resources.pool.trim();
                attempt = attempt.after_limit(limit, dl, target.eff_scale);
                let stepped = step_down_diagnostic(attempt, limit, actual, max);
                push_diagnostic_dedup_into(diagnostics, stepped);
            }
            result => return result,
        }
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
pub(super) mod tests {
    use std::collections::HashSet;

    use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

    use super::super::readback::{ensure_healthy, gpu_or_skip};
    use super::*;
    use crate::ir::{BlendMode, BooleanOp, MaskKind, StrokeAlign, StrokeCap, StrokeJoin};
    use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
    use crate::raster::display_list::{
        BgBlurSpec, DisplayListBuilder, PathFillRule, ResolvedPaint, StrokeSpec,
    };

    pub(in crate::raster::gpu) const MIB: usize = 1024 * 1024;
    pub(in crate::raster::gpu) const SIZE: [u32; 2] = [37, 21];
    const COLOR: ColorRgba = ColorRgba {
        r: 0.9,
        g: 0.35,
        b: 0.1,
        a: 0.5,
    };
    const PAINT: ResolvedPaint = ResolvedPaint::Solid(COLOR);
    const RULE: PathFillRule = PathFillRule::NonZero;
    const NODE: [f32; 2] = [20.0, 10.0];

    pub(in crate::raster::gpu) struct NoAssets;

    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    type Rendered = DesignResult<(Vec<u8>, Vec<CapabilityDiagnostic>)>;

    pub(in crate::raster::gpu) struct Rig {
        pub ctx: GpuContext,
        pipes: GpuPipelines,
        pool: TexturePool,
        images: GpuImageCache,
        pub budget: RequestMemoryBudget,
    }

    impl Rig {
        pub(in crate::raster::gpu) fn new(test: &str) -> Option<Self> {
            let ctx = gpu_or_skip(test)?;
            Some(Self {
                pipes: GpuPipelines::new(&ctx.device),
                pool: TexturePool::new(&ctx),
                images: GpuImageCache::new(&ctx),
                budget: RequestMemoryBudget::new(8 * MIB),
                ctx,
            })
        }

        pub(in crate::raster::gpu) fn resources(&mut self) -> GpuReplayResources<'_> {
            GpuReplayResources {
                ctx: &self.ctx,
                pipes: &self.pipes,
                pool: &mut self.pool,
                images: &mut self.images,
                assets: &NoAssets,
                budget: &self.budget,
            }
        }

        fn render(&mut self, dl: &DisplayList, background: Option<ColorRgba>) -> Rendered {
            let resources = self.resources();
            let target = GpuReplayTarget {
                viewport_ts: Transform2D::identity(),
                eff_scale: 1.0,
                target_size: SIZE,
                background,
            };
            let mut found = Vec::new();
            let (pixels, _res) =
                render_display_list_to_rgba_blocking(resources, dl, target, &mut found)?;
            Ok((pixels, found))
        }
    }

    fn cpu_render(dl: &DisplayList, background: Option<ColorRgba>) -> DesignResult<Vec<u8>> {
        let mut target = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
        if let Some(bg) = background {
            target.fill(color_to_skia(bg, 1.0));
        }
        let params = CpuReplayParams {
            viewport_ts: Transform::identity(),
            eff_scale: 1.0,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        let budget = RequestMemoryBudget::new(8 * MIB);
        CpuTinySkiaBackend::new(&NoAssets, budget).replay_into_pixmap(
            dl,
            &mut target,
            params,
            &mut Vec::new(),
        )?;
        let straight = target.pixels().iter().map(|p| p.demultiply());
        Ok(straight
            .flat_map(|c| [c.red(), c.green(), c.blue(), c.alpha()])
            .collect())
    }

    pub(in crate::raster::gpu) fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
        let budget = RequestMemoryBudget::new(MIB);
        let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
        build(&mut builder);
        builder.finish()
    }

    /// `PathId(0)` is a small rectangle and nothing else is defined.
    pub(in crate::raster::gpu) fn list_of(commands: Vec<PaintCmd>) -> DisplayList {
        list(|b| {
            let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0).unwrap());
            b.push_tiny_skia_path(&rect).unwrap();
            for cmd in commands {
                b.push_cmd(cmd).unwrap();
            }
        })
    }

    pub(in crate::raster::gpu) fn fill(path: PathId) -> PaintCmd {
        PaintCmd::FillPath {
            path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            node_size: NODE,
            paint: PAINT,
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        }
    }

    pub(in crate::raster::gpu) fn clip(path: PathId) -> PaintCmd {
        PaintCmd::PushClip {
            path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            inverted: false,
        }
    }

    fn isolated(bg_blurs: Vec<BgBlurSpec>) -> PaintCmd {
        PaintCmd::PushIsolatedLayer {
            opacity: 0.5,
            blend_mode: BlendMode::Multiply,
            layer_blur_radius: Some(2.0),
            bg_blurs,
            bounds_hint: None,
        }
    }

    fn pass_through() -> PaintCmd {
        PaintCmd::PushPassThroughLayer {
            opacity: 0.5,
            layer_blur_radius: Some(2.0),
            max_bg_blur_radius: 0.0,
            roi_scene_bounds: None,
        }
    }

    fn mask(kind: MaskKind, path: Option<PathId>) -> PaintCmd {
        PaintCmd::PushMaskGroup {
            kind,
            vector_mask: path.map(|path| (path, RULE, Transform2D::identity())),
        }
    }

    pub(in crate::raster::gpu) fn every_variant() -> DisplayList {
        let identity = Transform2D::identity();
        list(|b| {
            let rect = PathBuilder::from_rect(Rect::from_xywh(3.0, 2.0, 20.0, 10.0).unwrap());
            let path = b.push_tiny_skia_path(&rect).unwrap();
            let leaf = BooleanExpr::Leaf {
                path,
                fill_rule: RULE,
                transform: identity,
            };
            let expr = BooleanExpr::Combine {
                op: BooleanOp::Union,
                children: vec![leaf.clone(), leaf],
            };
            let bool_id = b.push_boolean(expr).unwrap();
            let blur = BgBlurSpec {
                path,
                fill_rule: RULE,
                transform: identity,
                radius: 3.0,
            };
            let begin = b.begin_subtree(Some([500.0, 500.0, 501.0, 501.0])).unwrap();
            for cmd in [
                fill(path),
                PaintCmd::StrokePath {
                    path,
                    fill_rule: RULE,
                    transform: identity,
                    node_size: NODE,
                    stroke: StrokeSpec {
                        weight: 2.0,
                        align: StrokeAlign::Inside,
                        cap: StrokeCap::None,
                        join: StrokeJoin::Miter,
                        miter_limit: 4.0,
                        dash_pattern: Vec::new(),
                        dash_offset: 0.0,
                        dashed_rrect: None,
                        open_shape: false,
                        svg_hairline_compat: false,
                    },
                    paint: PAINT,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                },
                clip(path),
                isolated(vec![blur]),
                fill(path),
                PaintCmd::PopIsolatedLayer,
                pass_through(),
                fill(path),
                PaintCmd::PopPassThroughLayer,
                PaintCmd::PopClip,
                mask(MaskKind::Vector, Some(path)),
                PaintCmd::BeginMaskContent,
                fill(path),
                PaintCmd::PopMaskGroup,
                mask(MaskKind::Luminance, None),
                fill(path),
                PaintCmd::BeginMaskContent,
                fill(path),
                PaintCmd::PopMaskGroup,
                PaintCmd::BackgroundBlur {
                    spec: blur,
                    opacity: 1.0,
                },
                PaintCmd::DropShadow {
                    source: EffectSource::Path {
                        path,
                        fill_rule: RULE,
                        transform: identity,
                    },
                    color: COLOR,
                    offset: [1.0, 2.0],
                    radius: 3.0,
                    spread: 1.0,
                    show_behind_node: false,
                    blend_mode: BlendMode::Normal,
                },
                PaintCmd::InnerShadow {
                    source: EffectSource::Boolean(bool_id),
                    color: COLOR,
                    offset: [1.0, 2.0],
                    radius: 3.0,
                    spread: 0.0,
                    blend_mode: BlendMode::Normal,
                },
                PaintCmd::FillBoolean {
                    bool_id,
                    transform: identity,
                    node_size: NODE,
                    paint: PAINT,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                },
                PaintCmd::StrokeBoolean {
                    bool_id,
                    transform: identity,
                    node_size: NODE,
                    weight: 1.0,
                    align: StrokeAlign::Outside,
                    paint: PAINT,
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                },
                PaintCmd::DrawSvgIcon {
                    tinted_svg: concat!(
                        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">"#,
                        r##"<rect width="4" height="4" fill="#123456"/></svg>"##
                    )
                    .to_owned(),
                    transform: identity,
                    svg_size: [4.0, 4.0],
                    node_size: [8.0, 8.0],
                },
            ] {
                b.push_cmd(cmd).unwrap();
            }
            b.end_subtree(begin).unwrap();
        })
    }

    #[test]
    fn replay_accepts_every_command_variant() {
        let dl = every_variant();
        let kinds: HashSet<_> = dl.commands.iter().map(std::mem::discriminant).collect();
        assert_eq!(kinds.len(), 19, "every PaintCmd but DrawInlineImage");
        cpu_render(&dl, None).unwrap();
        let Some(mut rig) = Rig::new("replay_accepts_every_command_variant") else {
            return;
        };
        let (pixels, _) = rig.render(&dl, None).unwrap();
        assert_eq!(pixels.len(), 37 * 21 * 4);
        ensure_healthy(&rig.ctx).unwrap();
    }

    #[test]
    fn replay_background_matches_cpu_bytes_and_keeps_recorded_diagnostics_once() {
        let recorded = CapabilityDiagnostic {
            code: "Recorded".to_owned(),
            node_id: None,
            message: "from the recorder".to_owned(),
        };
        let mut dl = list(|b| b.push_diagnostic_dedup(recorded.clone()).unwrap());
        // Must be ignored in favour of the target background, as on the CPU.
        dl.background = Some(ColorRgba::new(0.0, 1.0, 0.0, 1.0));
        let Some(mut rig) = Rig::new("replay_background_matches_cpu_bytes") else {
            return;
        };
        for background in [
            None,
            Some(ColorRgba::new(0.2, 0.7, 1.0, 1.0)),
            Some(COLOR),
            Some(ColorRgba::new(1.0, 0.613, 0.07, 0.013)),
            Some(ColorRgba::new(3.0, -1.0, 0.501, 0.998)),
        ] {
            let (pixels, found) = rig.render(&dl, background).unwrap();
            assert_eq!(pixels, cpu_render(&dl, background).unwrap());
            assert_eq!(found, std::slice::from_ref(&recorded));
            assert_eq!(rig.budget.current_bytes(), 0);
        }
    }

    #[test]
    fn replay_rejects_the_malformed_lists_the_cpu_rejects() {
        let subtree = |end_index| PaintCmd::BeginSubtree {
            cull_bounds: None,
            end_index,
        };
        let (rect, missing) = (PathId(0), PathId(9));
        let lists = [
            vec![subtree(0)],
            vec![subtree(2), subtree(2), PaintCmd::EndSubtree],
            vec![PaintCmd::EndSubtree],
            vec![PaintCmd::PopClip],
            vec![clip(rect)],
            vec![PaintCmd::PopIsolatedLayer],
            vec![PaintCmd::PopPassThroughLayer],
            vec![isolated(Vec::new())],
            vec![pass_through()],
            vec![isolated(Vec::new()), PaintCmd::PopPassThroughLayer],
            vec![
                isolated(Vec::new()),
                clip(rect),
                PaintCmd::PopIsolatedLayer,
                PaintCmd::PopClip,
            ],
            vec![
                clip(rect),
                isolated(Vec::new()),
                PaintCmd::PopClip,
                PaintCmd::PopIsolatedLayer,
            ],
            vec![PaintCmd::BeginMaskContent],
            vec![mask(MaskKind::Alpha, None), PaintCmd::PopMaskGroup],
            vec![mask(MaskKind::Vector, Some(rect)), PaintCmd::PopMaskGroup],
            vec![
                mask(MaskKind::Alpha, None),
                PaintCmd::BeginMaskContent,
                PaintCmd::BeginMaskContent,
            ],
            vec![mask(MaskKind::Alpha, Some(rect))],
            vec![fill(missing)],
            vec![clip(missing)],
            vec![PaintCmd::InnerShadow {
                source: EffectSource::Boolean(BooleanId(0)),
                color: COLOR,
                offset: [0.0; 2],
                radius: 1.0,
                spread: 0.0,
                blend_mode: BlendMode::Normal,
            }],
        ];
        let mut rig = Rig::new("replay_rejects_the_malformed_lists");
        for commands in lists {
            let dl = &list_of(commands);
            let cpu = cpu_render(dl, None);
            assert!(
                matches!(cpu, Err(DesignError::Internal(_))),
                "CPU accepted {:?}",
                dl.commands
            );
            if let Some(rig) = &mut rig {
                let gpu = rig.render(dl, None);
                assert!(
                    matches!(gpu, Err(DesignError::Internal(_))),
                    "GPU accepted {:?}",
                    dl.commands
                );
            }
        }
        if let Some(rig) = &rig {
            ensure_healthy(&rig.ctx).unwrap();
        }
    }

    #[test]
    fn replay_skips_past_the_pop_that_matches_the_layer() {
        let dl = list_of(vec![
            isolated(Vec::new()),
            pass_through(),
            isolated(Vec::new()),
            PaintCmd::PopIsolatedLayer,
            PaintCmd::PopPassThroughLayer,
            PaintCmd::PopIsolatedLayer,
            pass_through(),
        ]);
        for (push, next) in [(0, 6), (1, 5), (2, 4)] {
            assert_eq!(index_after_layer(&dl, push).unwrap(), next);
        }
        assert!(matches!(
            index_after_layer(&dl, 6),
            Err(DesignError::Internal(_))
        ));
    }
}
