//! Replays a [`DisplayList`] on the GPU by dispatching every command to its lane.

use std::ops::Range;

use super::device::{GpuContext, PoolTextureFormat, PooledTexture, TexturePool, VRAM_LIMIT};
use super::final_resolve::resolve_root;
use super::images::GpuImageCache;
use super::pipelines::GpuPipelines;
use super::readback::{READBACK_THREAD_REFUSED, readback_reported, wait_for_submitted_work_async};
use super::replay_draw::{self, BooleanStroke, DrawPaint, DrawState, PathStroke};
use super::replay_effects::Region;
use super::replay_effects::{self, IsolatedLayer, LayerStack, MaskGroup, PassThroughLayer, Shadow};
use super::replay_state::{
    FrameArea, GpuCost, GpuReplayInputs, GpuReplaySession, clear_color, internal,
};
use super::replay_supersample::{
    ReplayAttempt, SlicePlanner, Step, SupersamplePlan, limit_reason, out_of_memory_reason,
    step_diagnostic,
};
use super::slices::{Canvas, Frames, Need, Needs, Slice, SlicePlan, is_draw};
use super::{FLATTEN_LIMIT, GpuOutcome, GpuWorkTracker, WORK_LIMIT};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlurLook, CapabilityDiagnostic, ColorRgba, FigmaRounding, Transform2D, extend_diagnostics_dedup,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::effects::{
    layer_blur_px, progressive_blur_px, sharp_children_read_pad_px, sharp_drawn_bounds,
};
use crate::raster::exact::image_levels::ImageSampling;
use crate::raster::paint::background_bytes;
use crate::raster::push_diagnostic_dedup_into;
use crate::traits::AssetLookup;

#[path = "replay_helpers.rs"]
mod replay_helpers;
#[path = "replay_windows.rs"]
mod replay_windows;

pub(super) use replay_helpers::{boolean_expr, path_data, reads_around};
use replay_helpers::{check_source, index_after_layer, malformed, subtree_end};
use replay_windows::{Drawn, ListWindow};

/// What to render: `viewport_ts` maps scene units to target pixels and `eff_scale` scales effects.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuReplayTarget {
    pub viewport_ts: Transform2D,
    pub eff_scale: f32,
    pub target_size: [u32; 2],
    /// Used instead of `DisplayList::background`, as on the CPU.
    pub background: Option<ColorRgba>,
    pub rounding: FigmaRounding,
    pub look: BlurLook,
}

/// Long-lived GPU state plus the request's assets and host budget; VRAM is charged to `ctx`.
pub struct GpuReplayResources<'a> {
    pub ctx: &'a GpuContext,
    pub pipes: &'a mut GpuPipelines,
    pub pool: &'a mut TexturePool,
    pub images: &'a mut GpuImageCache,
    pub assets: &'a dyn AssetLookup,
    pub budget: &'a RequestMemoryBudget,
}

/// One replay of one display list into the current frame, which is its root.
struct ListReplay<'s, 'a, 'd> {
    session: &'s mut GpuReplaySession<'a>,
    draw: DrawState,
    layers: LayerStack,
    dl: &'d DisplayList,
    frames: &'d Frames,
    needs: Needs,
    drawn: &'d mut Drawn,
    open_subtrees: Vec<usize>,
}

/// Replays the whole list on top of what the current frame holds, all of which is needed.
pub(super) fn replay_commands(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
) -> DesignResult<()> {
    let core = current_core(session)?;
    replay_core(session, dl, core, None)
}

/// The layers of a list at the session's viewport.
pub(super) fn frames_of(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    commands: Range<usize>,
) -> DesignResult<Frames> {
    let canvas = Canvas {
        viewport_ts: session.viewport_ts,
        eff_scale: session.eff_scale,
        kernel: session.look.kernel,
        size: session.target_size,
        page_origin: dl.page_origin,
    };
    Frames::derive_for(dl, commands, &canvas, session.budget)
}

/// [`replay_commands`] where only `core` of the canvas is needed; the current frame holds what [`Needs::root`] says for it.
pub(super) fn replay_core(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    core: FrameArea,
    frames: Option<&Frames>,
) -> DesignResult<()> {
    let window = ListWindow {
        commands: 0..dl.commands.len(),
        core,
        frames,
        is_blurred: false,
    };
    let mut drawn = Drawn::nothing(dl, session.budget)?;
    replay_list(session, dl, window, &mut drawn)?;
    drawn.report_rest(session, dl)
}

/// The canvas texels of the current frame.
pub(super) fn current_core(session: &GpuReplaySession<'_>) -> DesignResult<FrameArea> {
    let frame = session.current_frame()?;
    let (origin, size) = (frame.origin.map(i64::from), frame.size.map(i64::from));
    let on_canvas = |v: i64| v.clamp(0, u32::MAX.into()) as u32;
    Ok(FrameArea {
        min: origin.map(on_canvas),
        max: [0, 1].map(|axis: usize| on_canvas(origin[axis] + size[axis])),
    })
}

/// Whether the current target frame extends outside `[0..session.target_size]`.
fn current_frame_outside_canvas(session: &GpuReplaySession<'_>) -> DesignResult<bool> {
    let frame = session.current_frame()?;
    Ok((0..2).any(|axis| {
        let start = i64::from(frame.origin[axis]);
        let end = start + i64::from(frame.size[axis]);
        start < 0 || end > i64::from(session.target_size[axis])
    }))
}

/// Replays one window of a list into the current frame and marks what of it is `drawn`.
fn replay_list(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    window: ListWindow<'_>,
    drawn: &mut Drawn,
) -> DesignResult<()> {
    let ListWindow {
        commands,
        core,
        frames,
        is_blurred,
    } = window;
    let derived;
    let frames = match frames {
        Some(frames) => frames,
        None => {
            derived = if current_frame_outside_canvas(session)? {
                let canvas = Canvas {
                    viewport_ts: session.viewport_ts,
                    eff_scale: session.eff_scale,
                    kernel: session.look.kernel,
                    size: session.target_size,
                    page_origin: dl.page_origin,
                };
                Frames::derive_bounds_only(dl, commands.clone(), &canvas, session.budget)?
            } else {
                frames_of(session, dl, commands.clone())?
            };
            &derived
        }
    };
    let end = commands.end;
    let mut replay = ListReplay {
        needs: Needs::of(frames, core, session.budget)?,
        frames,
        drawn,
        layers: LayerStack::above(session.target_stack.len(), is_blurred),
        session,
        draw: DrawState::default(),
        dl,
        open_subtrees: Vec::new(),
    };
    let mut idx = commands.start;
    while let Some(cmd) = dl.commands[..end].get(idx) {
        replay.session.submit_full()?;
        let need = replay.needs.at(idx);
        idx = match need {
            Some(Need::Skip) => index_after_layer(dl, idx)?,
            _ => {
                replay.before(need)?;
                if let Some(next) = replay.passed_over(idx, cmd)? {
                    next
                } else {
                    let next = replay.dispatch(idx, cmd, need)?;
                    if is_draw(cmd) {
                        replay.drawn.mark(idx..next);
                    }
                    // A layer that was not opened leaves the frame as it was.
                    if next == idx + 1 {
                        replay.after(need)?;
                    }
                    next
                }
            }
        };
    }
    if !replay.open_subtrees.is_empty() {
        return Err(malformed(idx, "subtree left open at the end of the list"));
    }
    replay.layers.finish()
}

impl ListReplay<'_, '_, '_> {
    /// Tells the frame that a command draws into what of it is still needed.
    fn before(&mut self, need: Option<Need>) -> DesignResult<()> {
        match need {
            Some(Need::BackgroundBlur(area)) => self.narrow(0, area),
            Some(Need::Below(area)) => self.narrow(1, area),
            Some(Need::Skip | Need::Layer(_) | Need::MaskContent(_)) | None => Ok(()),
        }
    }

    /// Tells a frame that a command has opened what of it is needed.
    fn after(&mut self, need: Option<Need>) -> DesignResult<()> {
        match need {
            Some(Need::Layer(area) | Need::MaskContent(area)) => self.narrow(0, area),
            Some(Need::Skip | Need::BackgroundBlur(_) | Need::Below(_)) | None => Ok(()),
        }
    }

    /// Leaves only `area` of the canvas to draw in the open frame that lies so far `below` the current one.
    fn narrow(&mut self, below: usize, area: FrameArea) -> DesignResult<()> {
        let frames = &mut self.session.target_stack;
        let index = frames.len().checked_sub(1 + below);
        let frame = index.and_then(|index| frames.get_mut(index));
        let frame = frame.ok_or_else(|| internal("a layer closes without a frame below it"))?;
        if !area.is_empty() {
            frame.needed = frame.own(area);
        }
        Ok(())
    }

    /// Runs one command and returns the index of the next one.
    fn dispatch(&mut self, idx: usize, cmd: &PaintCmd, need: Option<Need>) -> DesignResult<usize> {
        let dl = self.dl;
        let needed = match need {
            Some(Need::Layer(area)) => Some(area),
            _ => None,
        };
        let (session, draw, layers) = (&mut *self.session, &mut self.draw, &mut self.layers);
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
                if let Some(next) =
                    replay_draw::draw_glyph_run(session, draw, dl, &self.frames.boxes, idx)?
                {
                    return Ok(next);
                }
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
                let prog = dl.progressive_layer_blur(idx);
                let tex = dl.texture_layer(idx);
                let content_hint = bounds_hint.or_else(|| self.frames.bounds.get(idx));
                let layer = IsolatedLayer {
                    push: idx,
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    blur_radius: layer_blur_radius.unwrap_or(0.0),
                    progressive_blur: prog,
                    texture_spec: tex,
                    bg_blurs,
                    bounds_hint: content_hint,
                    needed,
                };
                if !replay_effects::push_isolated_layer(session, layers, layer)? {
                    return index_after_layer(dl, idx);
                }
                if let Some(spec) = tex {
                    let pop = index_after_layer(dl, idx)? - 1;
                    let drawn = &mut *self.drawn;
                    let content = |session: &mut GpuReplaySession<'_>| {
                        let window = ListWindow {
                            commands: idx + 1..pop,
                            core: current_core(session)?,
                            frames: None,
                            is_blurred: false,
                        };
                        replay_list(session, dl, window, drawn)
                    };
                    replay_effects::draw_textured_layer(session, spec, content_hint, content)?;
                    return Ok(pop);
                }
                if let Some(spec) = prog
                    .filter(|s| progressive_blur_px(session.look.kernel, *s, session.eff_scale) > 0)
                {
                    let pop = index_after_layer(dl, idx)? - 1;
                    let drawn = &mut *self.drawn;
                    let content = |session: &mut GpuReplaySession<'_>| {
                        let window = ListWindow {
                            commands: idx + 1..pop,
                            core: current_core(session)?,
                            frames: None,
                            is_blurred: true,
                        };
                        replay_list(session, dl, window, drawn)
                    };
                    let sharp_pad = sharp_children_read_pad_px(
                        dl,
                        idx + 1..pop,
                        session.viewport_ts,
                        session.eff_scale,
                        session.look.kernel,
                    );
                    let sharp_drawn = sharp_drawn_bounds(
                        dl,
                        idx + 1..pop,
                        session.viewport_ts,
                        (session.eff_scale, session.look.kernel),
                        session.budget,
                    )?;
                    let is_whole =
                        sharp_pad != [0, 0] || dl.commands[idx + 1..pop].iter().any(reads_around);
                    replay_effects::draw_progressive_blurred_layer(
                        session,
                        spec,
                        is_whole,
                        sharp_pad,
                        sharp_drawn,
                        content,
                    )?;
                    return Ok(pop);
                }
                if let Some(radius) = layer_blur_radius
                    .filter(|r| layer_blur_px(session.look.kernel, *r, session.eff_scale) > 0)
                {
                    let pop = index_after_layer(dl, idx)? - 1;
                    let drawn = &mut *self.drawn;
                    let content = |session: &mut GpuReplaySession<'_>| {
                        let window = ListWindow {
                            commands: idx + 1..pop,
                            core: current_core(session)?,
                            frames: None,
                            is_blurred: true,
                        };
                        replay_list(session, dl, window, drawn)
                    };
                    let is_whole = dl.commands[idx + 1..pop].iter().any(reads_around);
                    replay_effects::draw_blurred_layer(session, radius, is_whole, content)?;
                    return Ok(pop);
                }
            }
            PaintCmd::PopIsolatedLayer => {
                replay_effects::pop_isolated_layer(session, draw, layers, dl)?;
            }
            PaintCmd::PushPassThroughLayer {
                opacity,
                roi_scene_bounds,
            } => {
                let layer = PassThroughLayer {
                    opacity: *opacity,
                    roi_scene_bounds: *roi_scene_bounds,
                    needed,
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
                    bounds_hint: self.frames.bounds.get(idx),
                    needed,
                };
                replay_effects::push_mask_group(session, draw, layers, dl, group)?;
            }
            PaintCmd::BeginMaskContent => replay_effects::begin_mask_content(session, layers)?,
            PaintCmd::PopMaskGroup => replay_effects::pop_mask_group(session, draw, layers)?,
            PaintCmd::BackgroundBlur { spec, opacity } => {
                path_data(dl, spec.path)?;
                let in_layer = layers.alters();
                let prog = dl.progressive_bg_blur(idx, 0);
                replay_effects::apply_background_blur(
                    session,
                    draw,
                    layers,
                    dl,
                    spec,
                    prog,
                    *opacity,
                    (idx, in_layer),
                )?;
            }
            PaintCmd::Glass { spec, opacity } => {
                path_data(dl, spec.path)?;
                replay_effects::apply_glass(session, draw, layers, dl, spec, *opacity, idx)?;
            }
            PaintCmd::ApplyNoise { spec } => {
                replay_effects::apply_noise(session, spec)?;
            }
            PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. } => {
                check_source(dl, source)?;
                let Some((shadow, _)) = Shadow::of(cmd) else {
                    return Err(internal("a shadow command without a shadow"));
                };
                if let PaintCmd::DropShadow {
                    show_behind_node, ..
                } = cmd
                {
                    replay_effects::draw_drop_shadow(session, draw, dl, shadow, *show_behind_node)?;
                } else {
                    replay_effects::draw_inner_shadow(session, draw, dl, shadow)?;
                }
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

/// How one attempt draws a frame.
#[derive(Clone, Copy)]
struct Frame<'f> {
    target: GpuReplayTarget,
    attempt: ReplayAttempt,
    canvas: Canvas,
    plan: &'f SlicePlan,
    /// Of the whole list on `canvas`.
    frames: &'f Frames,
    /// As in [`GpuReplaySession`].
    pool_limit: u64,
}

/// What the slices of one attempt leave to each other.
struct Progress {
    /// Created by the first slice of several.
    output: Option<PooledTexture>,
    work: GpuWorkTracker,
    drawn: Drawn,
}

/// Replays `slice` into a root of its own and resolves that into the output; the last one reports what no slice drew.
fn replay_slice(
    resources: &mut GpuReplayResources<'_>,
    dl: &DisplayList,
    frame: Frame<'_>,
    slice: Slice,
    progress: &mut Progress,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<()> {
    let Frame {
        target,
        attempt,
        canvas,
        plan,
        frames,
        pool_limit,
    } = frame;
    let Progress {
        output,
        work,
        drawn,
    } = progress;
    let factor = attempt.factor();
    let inputs = GpuReplayInputs {
        ctx: resources.ctx,
        pipes: &*resources.pipes,
        vram: resources.ctx.vram_budget(),
        pool: resources.pool,
        images: resources.images,
        assets: resources.assets,
        budget: resources.budget,
        diagnostics,
        viewport_ts: canvas.viewport_ts,
        eff_scale: canvas.eff_scale,
        target_size: canvas.size,
        rounding: target.rounding,
    };
    let mut session = GpuReplaySession::new(inputs)?;
    session.work = work.clone();
    session.pool_limit = pool_limit;
    session.look = target.look;
    session.sampling = ImageSampling::of_export(dl.is_bicubic, target.rounding, factor as u8);
    session.supersample = factor;
    session.page_origin = dl.page_origin;
    if plan.slices.len() > 1 && output.is_none() {
        *output = Some(session.acquire_1x(PoolTextureFormat::Rgba8Unorm, target.target_size)?);
    }
    let background = clear_color(background_bytes(target.background));
    let origin = slice.origin.map(u32::cast_signed);
    session.push_target_frame(plan.root, origin, background)?;
    let root = session.current_frame_mut()?;
    root.whole = Region::full(canvas.size).seen_from(slice.origin.map(i64::from));
    let window = ListWindow {
        commands: 0..dl.commands.len(),
        core: slice.core,
        frames: Some(frames),
        is_blurred: false,
    };
    replay_list(&mut session, dl, window, drawn)?;
    if plan.slices.last() == Some(&slice) {
        drawn.report_rest(&mut session, dl)?;
    }
    let root = session.pop_target_frame()?;
    let size = plan.root.map(|side| side / factor);
    let resolved = resolve_root(&mut session, root, size, target.rounding)?;
    match output {
        Some(output) => copy_core(&mut session, &resolved, slice, factor, output)?,
        None => *output = Some(resolved),
    }
    *work = session.work.clone();
    session.finish()
}

/// Copies the resolved `slice` without its padding to its place in `output`.
fn copy_core(
    session: &mut GpuReplaySession<'_>,
    resolved: &PooledTexture,
    slice: Slice,
    factor: u32,
    output: &PooledTexture,
) -> DesignResult<()> {
    let at = |[x, y]: [u32; 2]| wgpu::Origin3d {
        x: x / factor,
        y: y / factor,
        z: 0,
    };
    let core = slice.core;
    let [width, height] = core.size().map(|side| side / factor);
    session.charge(GpuCost::new(0, u64::from(width) * u64::from(height)))?;
    let padding = [0, 1].map(|axis: usize| core.min[axis] - slice.origin[axis]);
    session.encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            origin: at(padding),
            ..resolved.texture().as_image_copy()
        },
        wgpu::TexelCopyTextureInfo {
            origin: at(core.min),
            ..output.texture().as_image_copy()
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    Ok(())
}

/// Draws all slices of one attempt on top of `work`, which counts for all of them together unless the plan splits it.
async fn replay_frame(
    resources: &mut GpuReplayResources<'_>,
    dl: &DisplayList,
    frame: Frame<'_>,
    work: GpuWorkTracker,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<PooledTexture> {
    let mut progress = Progress {
        output: None,
        work,
        drawn: Drawn::nothing(dl, resources.budget)?,
    };
    for (index, &slice) in frame.plan.slices.iter().enumerate() {
        if index > 0 {
            // Only what the GPU is done with can make room for layers of another size.
            wait_for_submitted_work_async(resources.ctx).await?;
            if frame.plan.splits_work {
                progress.work.restart_texel_ops();
            }
        }
        replay_slice(resources, dl, frame, slice, &mut progress, diagnostics)?;
    }
    progress
        .output
        .ok_or_else(|| internal("a frame without slices"))
}

/// Renders into a premultiplied `Rgba8Unorm` texture of the target size, drawn with two
/// texels along each side of an output pixel at every scale, and adds the recorded and the replay diagnostics without duplicates.
///
/// A 2x frame that needs too much memory is drawn in slices. One that still runs out of it is retried
/// in smaller slices, and one over the texel or the vertex cap in slices with caps of their own; only then does 1x replace them.
pub async fn render_display_list_to_texture_async(
    resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<PooledTexture> {
    let outcome = &mut GpuOutcome::Clean;
    render_display_list_to_texture_reported(resources, dl, target, diagnostics, outcome).await
}

/// [`render_display_list_to_texture_async`] that notes in `outcome` when a memory limit made it retry.
pub(super) async fn render_display_list_to_texture_reported(
    resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    outcome: &mut GpuOutcome,
) -> DesignResult<PooledTexture> {
    let cap = resources.ctx.vram_budget().limit_bytes();
    render_display_list_to_texture_reported_with_cap(
        resources,
        dl,
        target,
        cap,
        diagnostics,
        outcome,
    )
    .await
}

async fn render_display_list_to_texture_reported_with_cap(
    mut resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    cap: u64,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    outcome: &mut GpuOutcome,
) -> DesignResult<PooledTexture> {
    let _encode_span = crate::perf::span(crate::perf::Stage::GpuEncode);
    extend_diagnostics_dedup(diagnostics, dl.diagnostics.iter().cloned());
    let ctx = resources.ctx;
    let longest = ctx.limits.max_texture_dimension_2d;
    if let Some(forced) = ctx.forced_slices {
        push_diagnostic_dedup_into(diagnostics, forced.diagnostic());
    }
    let mut planner =
        SlicePlanner::new(dl, &target, resources.budget, longest, cap).forced(ctx.forced_slices);
    let single = SlicePlan::whole(target.target_size);
    let first = if ctx.single_texel {
        SupersamplePlan::Inactive
    } else {
        planner.first()?
    };
    let (mut attempt, mut plan) = match first {
        SupersamplePlan::Inactive => (ReplayAttempt::Single, single.clone()),
        SupersamplePlan::Active(plan) => (ReplayAttempt::Double, plan),
        SupersamplePlan::Refused { limit, actual, max } => {
            outcome.note_limit(limit);
            let refused = step_diagnostic(Step::Single, &limit_reason(limit, actual, max));
            push_diagnostic_dedup_into(diagnostics, refused);
            (ReplayAttempt::Single, single.clone())
        }
    };
    let (kept, mut steps) = (diagnostics.len(), Vec::new());
    loop {
        if let Some(inexact) = plan.inexact_diagnostic() {
            push_diagnostic_dedup_into(diagnostics, inexact);
        }
        let canvas = Canvas::of(&target, attempt.factor(), dl.page_origin);
        let (pool_limit, budget) = (planner.pool_limit(&plan), resources.budget);
        let mut derived = None;
        let frames = if attempt == ReplayAttempt::Single {
            Frames::derive(dl, &canvas, budget).map(|frames| &*derived.insert(frames))
        } else {
            planner.frames()
        };
        let drawn = match frames {
            Ok(frames) => {
                let frame = Frame {
                    target,
                    attempt,
                    canvas,
                    plan: &plan,
                    frames,
                    pool_limit,
                };
                replay_frame(
                    &mut resources,
                    dl,
                    frame,
                    GpuWorkTracker::default(),
                    diagnostics,
                )
                .await
            }
            Err(error) => Err(error),
        };
        let failed = match drawn {
            Err(error) if attempt != ReplayAttempt::Single => error,
            result => return result,
        };
        // Comes first, because a refused allocation can also surface as whatever failed after it.
        let mut has_refused = false;
        let (limit, reason) = if let Some(message) = ctx.take_out_of_memory() {
            *resources.images = GpuImageCache::new(ctx);
            has_refused = true;
            (VRAM_LIMIT, out_of_memory_reason(&message))
        } else if let DesignError::LimitExceeded { limit, actual, max } = failed {
            (limit, limit_reason(limit, actual, max))
        } else {
            return Err(failed);
        };
        outcome.note_limit(limit);
        // Submissions in flight still hold host budget and VRAM that the retry needs.
        wait_for_submitted_work_async(ctx).await?;
        resources.pool.trim();
        if has_refused {
            // One that failed to compile would stay invalid; the new ones allocate, so they come after the memory is free.
            *resources.pipes = GpuPipelines::new(&ctx.device);
        }
        super::pass_timer::reset();
        let smaller = match limit {
            VRAM_LIMIT => planner.smaller(&plan)?,
            WORK_LIMIT => planner.lighter(&plan)?,
            // Every slice counts its own vertices already.
            FLATTEN_LIMIT => planner.finer(&plan)?,
            _ => None,
        };
        let step = if let Some(smaller) = smaller {
            plan = smaller;
            Step::Slices(plan.slices.len())
        } else {
            (attempt, plan) = (ReplayAttempt::Single, single.clone());
            Step::Single
        };
        // Only what describes the frame that is finally returned may stay.
        diagnostics.truncate(kept);
        let stepped = step_diagnostic(step, &reason);
        let replaced =
            |old: &CapabilityDiagnostic| step == Step::Single || old.code == stepped.code;
        steps.retain(|old| !replaced(old));
        steps.push(stepped);
        for step in &steps {
            push_diagnostic_dedup_into(diagnostics, step.clone());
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
    let outcome = &mut GpuOutcome::Clean;
    render_display_list_to_rgba_reported(resources, dl, target, diagnostics, outcome).await
}

/// [`render_display_list_to_rgba_async`] that notes in `outcome` when a memory limit made it retry.
async fn render_display_list_to_rgba_reported(
    resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    outcome: &mut GpuOutcome,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let (ctx, budget, pool) = (resources.ctx, resources.budget, resources.pool);
    let resources = GpuReplayResources {
        pool: &mut *pool,
        ..resources
    };
    let texture =
        render_display_list_to_texture_reported(resources, dl, target, diagnostics, outcome)
            .await?;
    // Uploads and idle textures still in flight stay charged until their submission retires.
    wait_for_submitted_work_async(ctx).await?;
    // Idle textures stay charged and could leave no room for the staging buffer.
    pool.trim();
    let [width, height] = target.target_size;
    let vram = ctx.vram_budget();
    let (texture, straight) = (texture.texture(), Some(target.rounding));
    let (size, mut refused) = ([width, height], None);
    let read = readback_reported(ctx, (vram, budget), texture, size, straight, &mut refused).await;
    if let Some(message) = refused {
        let diagnostic = CapabilityDiagnostic {
            code: READBACK_THREAD_REFUSED.to_owned(),
            node_id: None,
            message,
        };
        push_diagnostic_dedup_into(diagnostics, diagnostic);
    }
    read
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

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn render_display_list_to_rgba_reported_blocking(
    resources: GpuReplayResources<'_>,
    dl: &DisplayList,
    target: GpuReplayTarget,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    outcome: &mut GpuOutcome,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    futures_executor::block_on(render_display_list_to_rgba_reported(
        resources,
        dl,
        target,
        diagnostics,
        outcome,
    ))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "replay_tests.rs"]
pub(in crate::raster) mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "replay_windows_tests.rs"]
mod window_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "replay_limits_tests.rs"]
mod limits_tests;
