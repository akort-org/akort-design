//! Draws into the current frame; each `draw_*` cuts its area at the clips' scissor, charges its work, calls `sync_clips`, and acquires and uploads everything before opening a pass.

use std::sync::Arc;

use kurbo::Affine;
use tiny_skia::{Rect, Transform};
use wgpu::BindingResource as Binding;

pub use self::boolean::BooleanPipelines;
pub(in crate::raster::gpu) use self::coverage::path_samples;
use self::coverage::{
    CachedBoolean, average_coverage, boolean_coverage, boolean_extent, canvas_path_bounds,
    moved_boolean, opaque_core, rasterize_path, stroke_coverage,
};
use self::encode::{Cover, CoverInputs, PixelRect, bind, msaa_texels, view, white_uniform};
pub(super) use self::encode::{Fan, FanTarget};
pub use self::hard_shadow::{
    HardShadow, ShadowOutline, draw_hard_boolean_shadow, draw_hard_shadow,
};
use self::paint::{
    GRADIENT_READS, ReadyPaint, adjustment_ops, rect_path, report_unusable_image, resolve_paint,
};
use self::runs::RunShape;
use super::device::PooledTexture;
use super::flatten::{CanvasTransform, FlattenedPath, Outline, WindingRoute};
use super::images::GpuImage;
use super::pack::{
    CardPlace, PAINT_BLEND_SHIFT, PAINT_FLAG_ADJUSTED, PAINT_FLAG_BLANK_BACKDROP, PAINT_FLAG_CARD,
    PAINT_FLAG_NEAREST, PAINT_FLAG_TEXELS, PAINT_KIND_IMAGE, PAINT_KIND_SOLID, PaintUniform,
    blend_id,
};
use super::replay::path_data;
use super::replay_effects::Region;
use super::replay_state::{
    ClipMark, FrameArea, GpuCost, GpuReplaySession, MAX_DRAW_TEXEL_OPS, scissored_fan_cost,
    strip_areas, stroke_res_scale,
};
use crate::error::DesignResult;
use crate::ir::{BlendMode, CapabilityDiagnostic, StrokeAlign, Transform2D};
use crate::raster::display_list::{
    BooleanId, DisplayList, EffectSource, InlineImage, PathData, PathFillRule, PathId,
    ResolvedPaint, StrokeSpec,
};
use crate::raster::exact::paint_space::NodeBox;
use crate::raster::hairline::{hairline_coverage, hairline_opacity, hairline_outline};
use crate::raster::paint::{is_custom_blend_mode, samples_nearest};
use crate::raster::push_diagnostic_dedup_into;

mod boolean;
mod card;
mod coverage;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod direct_tests;
mod encode;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod filtered_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod gradient_tests;
mod hard_shadow;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod origin_tests;
mod paint;
mod report;
mod runs;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

/// Private state of the draw lane for one replay.
#[derive(Debug, Default)]
pub struct DrawState {
    /// The latest Boolean, because its fills, strokes and shadows follow each other.
    boolean: Option<CachedBoolean>,
    /// Open clips of all frames, innermost last.
    clips: Vec<ClipSource>,
}

/// Recorded outline of an open clip, from which other frames can clip to it as well.
#[derive(Debug, Clone, Copy)]
pub(super) struct ClipSource {
    /// Without a path nothing is left visible.
    path: Option<(PathId, PathFillRule, Transform2D)>,
    pub(super) inverted: bool,
}

impl ClipSource {
    /// What it keeps or, if it is inverted, hides; `None` without a path.
    pub(super) fn outline(&self) -> Option<EffectSource> {
        let (path, fill_rule, transform) = self.path?;
        Some(EffectSource::Path {
            path,
            fill_rule,
            transform,
        })
    }

    /// Outline in pixels of the current frame, whichever frame the clip belongs to.
    pub(super) fn flatten(
        &self,
        session: &mut GpuReplaySession<'_>,
        dl: &DisplayList,
    ) -> DesignResult<FlattenedPath> {
        let Some((path, rule, transform)) = self.path else {
            let (path, rule) = (PathData::empty(), PathFillRule::NonZero);
            return session.flatten(&path, rule, &Transform2D::identity().into());
        };
        let canvas_ts = session.canvas_ts(transform)?;
        session.flatten(path_data(dl, path)?, rule, &canvas_ts)
    }
}

impl DrawState {
    /// Clips the current frame by a path that the dispatcher has checked.
    pub(super) fn push_clip(
        &mut self,
        session: &mut GpuReplaySession<'_>,
        dl: &DisplayList,
        path: Option<(PathId, PathFillRule, Transform2D)>,
        inverted: bool,
    ) -> DesignResult<()> {
        let clip = ClipSource { path, inverted };
        let flat = clip.flatten(session, dl)?;
        session.push_clip(Arc::new(flat), inverted)?;
        self.clips.push(clip);
        Ok(())
    }

    pub(super) fn pop_clip(&mut self, session: &mut GpuReplaySession<'_>) -> DesignResult<()> {
        session.pop_clip()?;
        self.clips.pop();
        Ok(())
    }

    /// Open clips of all frames, innermost last.
    pub(super) fn open_clips(&self) -> &[ClipSource] {
        &self.clips
    }
}

/// How a shape is painted; `transform` maps node-local units into the scene, not the canvas.
#[derive(Debug, Clone, Copy)]
pub struct DrawPaint<'c> {
    pub transform: Transform2D,
    pub node_size: [f32; 2],
    pub paint: &'c ResolvedPaint,
    pub blend_mode: BlendMode,
    pub opacity: f32,
}

/// Base path and stroke style; `fill_rule` belongs to the base path and drives the align clip.
#[derive(Debug, Clone, Copy)]
pub struct PathStroke<'c> {
    pub path: PathId,
    pub fill_rule: PathFillRule,
    pub stroke: &'c StrokeSpec,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BooleanStroke {
    pub weight: f32,
    pub align: StrokeAlign,
}

/// Pixel rectangle of the current frame; it may reach outside the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskRegion {
    pub origin: [i32; 2],
    pub size: [u32; 2],
}

pub use self::report::{report_undrawn, reports_undrawn};
pub(super) use self::runs::draw_glyph_run;

/// What a paint fills, in frame pixels.
#[derive(Clone, Copy)]
enum Shape<'s> {
    Path(&'s FlattenedPath),
    /// Glyphs that count once where they overlap.
    Run(&'s RunShape),
    /// Samples of a mask whose first texel lies at `corner` and which covers nothing outside of `area`.
    Mask {
        texture: &'s PooledTexture,
        corner: [i32; 2],
        area: PixelRect,
    },
}

/// Draws under one more clip, which is gone again afterwards.
fn with_clip(
    session: &mut GpuReplaySession<'_>,
    clip: FlattenedPath,
    inverted: bool,
    draw: impl FnOnce(&mut GpuReplaySession<'_>) -> DesignResult<()>,
) -> DesignResult<()> {
    session.push_clip(Arc::new(clip), inverted)?;
    let drawn = draw(session);
    session.pop_clip()?;
    drawn
}

fn visible(session: &GpuReplaySession<'_>, area: PixelRect) -> DesignResult<Option<FrameArea>> {
    session.visible_area(area.min.map(i64::from), area.max.map(i64::from))
}

/// Paints `shape` under the active clips; a shape outside the frame or their boxes costs nothing.
fn paint_shape(
    session: &mut GpuReplaySession<'_>,
    shape: Shape<'_>,
    paint: &ReadyPaint,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let area = match shape {
        Shape::Path(flat) => PixelRect::touching(flat.cover_bbox),
        Shape::Run(run) => run.area,
        Shape::Mask { area, .. } => area,
    };
    let Some(seen) = visible(session, area)? else {
        return Ok(());
    };
    let is_direct =
        matches!(blend_mode, BlendMode::PassThrough | BlendMode::Normal) && paint.is_direct();
    let high_winding = match shape {
        Shape::Path(flat) => flat.route != WindingRoute::Stencil8,
        Shape::Run(_) => false,
        Shape::Mask { .. } => true,
    };
    let row_step = if paint.uniform.cubic_texel != 0 { 2 } else { 1 };
    let draw_part = |session: &mut GpuReplaySession<'_>, part: FrameArea| -> DesignResult<()> {
        let frame_size = session.current_frame()?.size;
        let [w, h] = part.size();
        let probe_h = h.clamp(1, 2);
        let shape_ops = match shape {
            Shape::Path(flat) => scissored_fan_cost(flat, part, frame_size).submit_ops,
            Shape::Run(run) => run.cost(part, frame_size).submit_ops,
            Shape::Mask { .. } => msaa_texels(part.size()),
        };
        let read_per_row = cover_read_cost(&paint.uniform, [w, probe_h], !is_direct, high_winding)
            .submit_ops
            .div_ceil(u64::from(probe_h));
        let ops_per_row = read_per_row.saturating_add(shape_ops.div_ceil(u64::from(h.max(1))));
        for strip in strip_areas(part, ops_per_row, MAX_DRAW_TEXEL_OPS, row_step) {
            let rect = PixelRect {
                min: strip.min.map(|v| v as i32),
                max: strip.max.map(|v| v as i32),
            };
            cover_shape(session, shape, rect, paint, blend_mode)?;
        }
        Ok(())
    };
    if paint.card.is_none() {
        return draw_part(session, seen);
    }
    let origin = session.current_frame()?.origin;
    for part in card::parts(seen, origin) {
        draw_part(session, part)?;
    }
    Ok(())
}

/// Reads of a cover of `size`: gradient table and noise, image taps, backdrop and high-winding loads.
fn cover_read_cost(
    uniform: &PaintUniform,
    size: [u32; 2],
    reads_backdrop: bool,
    high_winding: bool,
) -> GpuCost {
    let reads_texels = uniform.flags & PAINT_FLAG_TEXELS != 0;
    let per_sample = reads_backdrop || high_winding || reads_texels;
    let [width, height] = size.map(u64::from);
    let fragments = if per_sample {
        msaa_texels(size)
    } else {
        // Both triangles of the quad shade its diagonal.
        (width * height).saturating_add(width + height)
    };
    let gradient_reads = match uniform.paint_kind {
        PAINT_KIND_SOLID | PAINT_KIND_IMAGE => 0,
        _ => fragments.saturating_mul(GRADIENT_READS),
    };
    let (image_reads, adjust_extra) = if uniform.paint_kind == PAINT_KIND_IMAGE {
        // Four texels are the bilinear footprint.
        let taps = if let Some(kernel) = &uniform.cubic {
            4 * u64::from(kernel.reach.unsigned_abs()).pow(2)
        } else if uniform.cell_texels.is_some() {
            4
        } else if reads_texels || uniform.flags & PAINT_FLAG_NEAREST != 0 {
            1
        } else {
            4
        };
        // The draw of one texel of each output pixel reads nothing for the other three.
        let reading = match uniform.cubic_texel {
            0 => fragments,
            _ => msaa_texels(size.map(|side| side.div_ceil(2))),
        };
        let extra = if uniform.flags & PAINT_FLAG_ADJUSTED != 0 {
            reading.saturating_mul(adjustment_ops(uniform.adjustments))
        } else {
            0
        };
        (reading.saturating_mul(taps), extra)
    } else {
        (0, 0)
    };
    let backdrop_reads = if reads_backdrop { msaa_texels(size) } else { 0 };
    let winding_reads = if high_winding { msaa_texels(size) } else { 0 };
    let total = gradient_reads
        .saturating_add(image_reads)
        .saturating_add(backdrop_reads)
        .saturating_add(winding_reads);
    GpuCost::weighted(0, total, total.saturating_add(adjust_extra))
}

fn cover_shape(
    session: &mut GpuReplaySession<'_>,
    shape: Shape<'_>,
    area: PixelRect,
    paint: &ReadyPaint,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let Some(visible) = visible(session, area)? else {
        return Ok(());
    };
    let size = session.current_frame()?.size;
    let mut uniform = paint.uniform;
    uniform.viewport_size = size.map(|side| side as f32);
    uniform.flags |= blend_id(blend_mode, session.rounding) << PAINT_BLEND_SHIFT;
    let is_direct =
        matches!(blend_mode, BlendMode::PassThrough | BlendMode::Normal) && paint.is_direct();
    let (flat, mask, cost) = match shape {
        Shape::Path(flat) => {
            let cost = scissored_fan_cost(flat, visible, size).plus(GpuCost::new(1, 0));
            (Some(flat), None, cost)
        }
        Shape::Run(run) => (None, None, run.cost(visible, size)),
        Shape::Mask {
            texture, corner, ..
        } => {
            uniform.coverage_corner = corner;
            let cost = GpuCost::new(1, msaa_texels(visible.size()));
            (None, Some(texture), cost)
        }
    };
    // The samples of a mask take the place of a float winding.
    let high_winding =
        mask.is_some() || flat.is_some_and(|flat| flat.route != WindingRoute::Stencil8);
    let reads = cover_read_cost(&uniform, visible.size(), !is_direct, high_winding);
    session.charge(cost.plus(reads))?;
    let backdrop = if is_direct {
        None
    } else {
        let backdrop = session.backdrop_unless_blank(visible)?;
        if backdrop.is_none() {
            uniform.flags |= PAINT_FLAG_BLANK_BACKDROP;
        }
        Some(backdrop)
    };
    let clipped = session.sync_clips(visible)?;

    let reads_texels = uniform.flags & PAINT_FLAG_TEXELS != 0;
    let mut table = paint.gradient.clone();
    if let Some(card) = &paint.card {
        let (first_tile, places) = card::table(session, card, visible, uniform.origin)?;
        uniform.flags |= PAINT_FLAG_CARD;
        uniform.card = Some(CardPlace {
            sides: card.sides(),
            first_tile,
        });
        table = Some(places);
    }
    let uniform = session.upload_paint_uniform(&uniform)?;
    let quad = PixelRect {
        min: visible.min.map(|v| v as i32),
        max: visible.max.map(|v| v as i32),
    };
    let quad = session.upload_vertices(&quad.quad())?;
    let (mut fan, mut winding) = (None, None);
    if let Some(flat) = flat {
        let mesh = session.upload_mesh(flat)?;
        let ready = Fan::new(session, flat, Some(mesh), uniform.clone())?;
        winding = ready.winding(session, size, visible)?;
        fan = Some(ready);
    }
    let run = match shape {
        Shape::Run(run) => Some(run.ready(session, &uniform, visible)?),
        Shape::Path(_) | Shape::Mask { .. } => None,
    };
    let (pipes, dummies) = (session.pipes, &session.pipes.dummies);
    let backdrop_group = backdrop.as_ref().map(|backdrop| {
        let samples = backdrop.as_ref().map(view);
        let samples = samples.as_ref().unwrap_or(&dummies.dummy_msaa_4x_rgba);
        let resources = [Binding::TextureView(samples)];
        bind(session, &pipes.layouts.blend_bg2_bgl, &resources)
    });
    let inputs = CoverInputs {
        gradient: table.as_ref(),
        image: paint.image.as_deref(),
        winding: mask.or(winding.as_ref()),
    };
    let cover = Cover::new(session, quad, uniform, inputs)?;
    let stencil_fan = fan.as_ref().filter(|_| winding.is_none());
    let pipelines = match (is_direct, high_winding) {
        (true, true) => &pipes.cover_direct_hw_4x,
        (true, false) if reads_texels => &pipes.cover_direct_texels_stencil_4x,
        (true, false) => &pipes.cover_direct_stencil_4x,
        (false, true) => &pipes.cover_blend_hw_4x,
        (false, false) => &pipes.cover_blend_stencil_4x,
    };
    let pipeline = pipelines.select(clipped);
    // The scissor also keeps the fan off samples whose stencil the quad would not reset.
    let pass = session.frame_pass(visible)?;
    if let Some(fan) = stencil_fan {
        fan.stencil(pass, pipes, FanTarget::Color);
    }
    if let Some(run) = &run {
        run.stencil(pass, pipes);
    }
    cover.draw(pass, pipeline, backdrop_group.as_ref());
    Ok(())
}

fn fill_path<'p>(
    session: &mut GpuReplaySession<'_>,
    path: impl Into<Outline<'p>>,
    fill_rule: PathFillRule,
    paint: &ReadyPaint,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let flat = session.flatten(path, fill_rule, &paint.canvas_ts)?;
    paint_shape(session, Shape::Path(&flat), paint, blend_mode)
}

/// Resets the depth of `clears` to 0.0 and marks uploaded `clips` in their boxes, charging each bounded draw.
pub fn encode_clip_marks(
    session: &mut GpuReplaySession<'_>,
    clears: &[FrameArea],
    clips: &[ClipMark],
) -> DesignResult<()> {
    let size = session.current_frame()?.size;
    let uniform = session.upload_paint_uniform(&white_uniform(size))?;
    let mut marks = Vec::with_capacity(clips.len());
    for ClipMark { clip, boxes } in clips {
        let fan = Fan::new(session, &clip.flat, clip.mesh.clone(), uniform.clone())?;
        let [first, ..] = boxes[..] else { continue };
        let winding = fan.winding(session, size, first)?.map(|winding| {
            let pipes = session.pipes;
            let accumulated = view(&winding);
            let resources = [&accumulated, &pipes.dummies.dummy_msaa_4x_rg16f];
            let resources = resources.map(Binding::TextureView);
            let group = bind(session, &pipes.layouts.stencil_bg1_winding_bgl, &resources);
            // Held until the pass is recorded, so that no later clip reuses the texture.
            (winding, group)
        });
        marks.push((fan, &clip.flat, clip.inverted, boxes, winding));
    }

    if let Some((fan, ..)) = marks.first() {
        let [width, height] = size.map(|side| side as f32);
        for area in clears {
            let ops_per_row = msaa_texels([area.size()[0], 1]);
            for strip in strip_areas(*area, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
                session.charge(GpuCost::new(1, msaa_texels(strip.size())))?;
                let pipe = &session.pipes.depth_clip_normal_8bit_4x;
                let pass = session.colorless_pass(strip)?;
                // An empty depth range turns the 1.0 that this pipeline marks unstencilled samples with into 0.0.
                pass.set_viewport(0.0, 0.0, width, height, 0.0, 0.0);
                fan.fullscreen(pass, pipe, None);
                pass.set_viewport(0.0, 0.0, width, height, 0.0, 1.0);
            }
        }
    }
    for (fan, flat, inverted, boxes, winding) in &marks {
        let group = winding.as_ref().map(|(_, group)| group);
        for area in *boxes {
            let [w, h] = area.size();
            let total = GpuCost::new(1, msaa_texels([w, h]))
                .plus(scissored_fan_cost(flat, *area, size))
                .submit_ops;
            let ops_per_row = total.div_ceil(u64::from(h.max(1)));
            for strip in strip_areas(*area, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
                let cost = GpuCost::new(1, msaa_texels(strip.size()))
                    .plus(scissored_fan_cost(flat, strip, size));
                session.charge(cost)?;
                let pipes = session.pipes;
                let mark = match (inverted, group.is_some()) {
                    (false, false) => &pipes.depth_clip_normal_8bit_4x,
                    (true, false) => &pipes.depth_clip_inverted_8bit_4x,
                    (false, true) => &pipes.depth_clip_normal_hw_4x,
                    (true, true) => &pipes.depth_clip_inverted_hw_4x,
                };
                let pass = session.colorless_pass(strip)?;
                if group.is_none() {
                    fan.stencil(pass, pipes, FanTarget::Color);
                }
                fan.fullscreen(pass, mark, group);
            }
        }
    }
    Ok(())
}

/// Fills `path`, which the dispatcher has checked to exist.
pub fn draw_fill_path(
    session: &mut GpuReplaySession<'_>,
    _draw: &mut DrawState,
    dl: &DisplayList,
    path: PathId,
    fill_rule: PathFillRule,
    paint: DrawPaint<'_>,
) -> DesignResult<()> {
    let is_sharp_rect = dl.is_sharp_rect(path, paint.node_size);
    let is_cut = dl.is_in_its_node(path, paint.node_size);
    let path = path_data(dl, path)?;
    if path.is_empty() {
        return Ok(());
    }
    match resolve_paint(session, dl, &paint)? {
        Some(ready) if is_sharp_rect && ready.has_wide_pixels() => fill_filtered_rect(
            session,
            path,
            fill_rule,
            ready,
            paint.node_size,
            paint.blend_mode,
        ),
        Some(mut ready) => {
            if is_cut && let Some(kernel) = &mut ready.uniform.cubic {
                kernel.cut_to_bounds(ready.canvas_ts.to_canvas(), path.bounds);
            }
            fill_path(session, path, fill_rule, &ready, paint.blend_mode)
        }
        None => Ok(()),
    }
}

/// Fills a rect with a filtered image, of which Figma takes the coverage where it takes the colour: once per pass and output pixel.
///
/// That point lies half a texel beside the sample of each of the four texels, so each gets a draw of its own.
fn fill_filtered_rect<'p>(
    session: &mut GpuReplaySession<'_>,
    path: impl Into<Outline<'p>> + Copy,
    fill_rule: PathFillRule,
    mut paint: ReadyPaint,
    node_size: [f32; 2],
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let node = NodeBox::on_pixels(paint.canvas_ts.to_canvas(), node_size, 2);
    let canvas_ts = paint.canvas_ts.placed(node.node_to_canvas(node_size));
    for (texel, shift) in (1..).zip([[-0.5, -0.5], [0.5, -0.5], [-0.5, 0.5], [0.5, 0.5]]) {
        paint.canvas_ts = canvas_ts.moved(shift);
        paint.uniform.cubic_texel = texel;
        fill_path(session, path, fill_rule, &paint, blend_mode)?;
    }
    Ok(())
}

/// Strokes a path that the dispatcher has checked to exist; `cmd_idx` keys `expanded_stroke`.
pub fn draw_stroke_path(
    session: &mut GpuReplaySession<'_>,
    _draw: &mut DrawState,
    dl: &DisplayList,
    cmd_idx: usize,
    stroke: PathStroke<'_>,
    paint: DrawPaint<'_>,
) -> DesignResult<()> {
    // Both the ring and its clip have cubic corners.
    let base = path_data(dl, stroke.path)?.cubic();
    if paint.opacity <= 0.0 || base.is_empty() {
        return Ok(());
    }
    // As on the CPU, a missing image is reported even when the stroke has no outline.
    report_unusable_image(session, paint.paint)?;
    let (spec, blend_mode) = (stroke.stroke, paint.blend_mode);
    let canvas_ts = session.canvas_ts(paint.transform)?;
    let shaded = matches!(
        paint.paint,
        ResolvedPaint::Solid(_)
            | ResolvedPaint::Constant(_)
            | ResolvedPaint::LinearGradient { .. }
            | ResolvedPaint::RadialGradient { .. }
    );
    if spec.svg_hairline_compat
        && shaded
        && !is_custom_blend_mode(blend_mode)
        && let Some(coverage) = hairline_coverage(spec.weight, canvas_ts.to_skia())
    {
        return draw_hairline(session, dl, base, spec, coverage, &paint);
    }

    let res_scale = stroke_res_scale(&canvas_ts);
    let Some(expanded) =
        session.expanded_stroke(cmd_idx, base, paint.node_size, spec, res_scale)?
    else {
        return Ok(());
    };
    let Some(ready) = resolve_paint(session, dl, &paint)? else {
        return Ok(());
    };
    let outline = session.flatten(&expanded.stroke_path, expanded.fill_rule, &canvas_ts)?;
    let shape = Shape::Path(&outline);
    match expanded.align_clip_inverted {
        None => paint_shape(session, shape, &ready, blend_mode)?,
        // Off-frame outlines need no clip, which would have to be flattened.
        Some(_) if PixelRect::touching(outline.cover_bbox).is_empty() => {}
        Some(inverted) => {
            let clip = session.flatten(base, stroke.fill_rule, &canvas_ts)?;
            with_clip(session, clip, inverted, |s| {
                paint_shape(s, shape, &ready, blend_mode)
            })?;
        }
    }
    match &expanded.arrow_caps_path {
        Some(caps) => fill_path(session, caps, PathFillRule::NonZero, &ready, blend_mode),
        None => Ok(()),
    }
}

fn draw_hairline(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    base: &PathData,
    spec: &StrokeSpec,
    coverage: f32,
    paint: &DrawPaint<'_>,
) -> DesignResult<()> {
    let Some(mut ready) = resolve_paint(session, dl, paint)? else {
        return Ok(());
    };
    ready.uniform.opacity *= hairline_opacity(coverage, paint.blend_mode);
    let canvas = ready.canvas_ts.to_skia();
    let outline = session.with_reclaim(|s| hairline_outline(base, spec, canvas, s.budget))?;
    let Some((outline, _res)) = outline else {
        return Ok(());
    };
    let flat = session.flatten(
        &outline,
        PathFillRule::NonZero,
        &ready.canvas_ts.of_canvas_paths(),
    )?;
    paint_shape(session, Shape::Path(&flat), &ready, paint.blend_mode)
}

/// Only the root expression is checked to exist; the CPU's paint rect always contains the coverage, so `_cmd_idx` is not needed to size it.
pub fn draw_fill_boolean(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    _cmd_idx: usize,
    id: BooleanId,
    paint: DrawPaint<'_>,
) -> DesignResult<()> {
    draw_boolean(session, draw, dl, id, None, paint)
}

/// Same contract as [`draw_fill_boolean`].
pub fn draw_stroke_boolean(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    _cmd_idx: usize,
    id: BooleanId,
    stroke: BooleanStroke,
    paint: DrawPaint<'_>,
) -> DesignResult<()> {
    if !stroke.weight.is_finite() || stroke.weight <= 0.0 {
        return Ok(());
    }
    draw_boolean(session, draw, dl, id, Some(stroke), paint)
}

fn draw_boolean(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    id: BooleanId,
    stroke: Option<BooleanStroke>,
    paint: DrawPaint<'_>,
) -> DesignResult<()> {
    // The CPU fills a node-local rect through the mask, and a singular transform flattens that rect.
    let canvas = session.canvas_ts(paint.transform)?.to_skia();
    if paint.opacity <= 0.0 || canvas.invert().is_none() {
        return Ok(());
    }
    let frame = Region::full(session.current_frame()?.size);
    let Some(wanted) = session.needed_area(frame.min, frame.max)? else {
        return Ok(());
    };
    let wanted = PixelRect::of(Region::of(wanted));
    let stroked;
    let coverage = match stroke {
        Some(stroke) => {
            stroked = stroke_coverage(session, draw, dl, id, stroke, wanted)?;
            stroked.as_ref()
        }
        None => boolean_coverage(session, draw, dl, id, wanted)?,
    };
    let Some(coverage) = coverage else {
        return Ok(());
    };
    let Some(ready) = resolve_paint(session, dl, &paint)? else {
        return Ok(());
    };
    let frame = PixelRect::of(frame);
    let shape = Shape::Mask {
        texture: &coverage.mask,
        corner: coverage.area.min,
        area: coverage.bounds.intersect(coverage.area).intersect(frame),
    };
    paint_shape(session, shape, &ready, paint.blend_mode)
}

/// The node-local rectangle `[0, 0, node_size]` that an image is stretched over.
struct ImageQuad {
    canvas_ts: CanvasTransform,
    canvas: Transform,
    node_size: [f32; 2],
    path: PathData,
}

impl ImageQuad {
    /// `None` when the rectangle is empty or collapses on the canvas.
    fn new(
        session: &GpuReplaySession<'_>,
        transform: Transform2D,
        node_size: [f32; 2],
    ) -> DesignResult<Option<Self>> {
        let canvas_ts = session.canvas_ts(transform)?;
        let canvas = canvas_ts.to_skia();
        let [width, height] = node_size;
        let area = Rect::from_xywh(0.0, 0.0, width, height).filter(|_| width > 0.0 && height > 0.0);
        let (Some(_), Some(area)) = (canvas.invert(), area) else {
            return Ok(None);
        };
        Ok(Some(Self {
            canvas_ts,
            canvas,
            node_size,
            path: rect_path(area),
        }))
    }

    fn image_to_canvas(&self, image: &GpuImage) -> Transform {
        let (width, height) = image.size();
        let [node_w, node_h] = self.node_size;
        self.canvas
            .pre_scale(node_w / width as f32, node_h / height as f32)
    }

    fn fill(
        self,
        session: &mut GpuReplaySession<'_>,
        image: Arc<GpuImage>,
        nearest: bool,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> DesignResult<()> {
        session.retain_image(Arc::clone(&image));
        let (width, height) = image.size();
        let node = NodeBox::new(self.canvas_ts.to_canvas(), self.node_size);
        let origin = session.current_frame()?.origin;
        let ready = ReadyPaint {
            uniform: PaintUniform {
                space: node.paint_space(Affine::IDENTITY).seen_from(origin),
                opacity: opacity.clamp(0.0, 1.0),
                paint_kind: PAINT_KIND_IMAGE,
                flags: if nearest { PAINT_FLAG_NEAREST } else { 0 },
                image_size: [width as f32, height as f32],
                ..white_uniform([1; 2])
            },
            canvas_ts: self.canvas_ts,
            gradient: None,
            card: None,
            image: Some(image),
        };
        let rule = PathFillRule::NonZero;
        fill_path(session, &self.path, rule, &ready, blend_mode)
    }
}

/// Rasterizes an icon at its size on the canvas; `None` when it collapses there.
fn svg_icon_image(
    session: &mut GpuReplaySession<'_>,
    tinted_svg: &str,
    transform: Transform2D,
    svg_size: [f32; 2],
    node_size: [f32; 2],
) -> DesignResult<Option<(ImageQuad, Arc<GpuImage>)>> {
    let node_size = node_size.map(|side| side.max(1.0));
    let Some(quad) = ImageQuad::new(session, transform, node_size)? else {
        return Ok(None);
    };
    // One texel per frame pixel; the slack absorbs rounding above a whole number.
    let canvas = quad.canvas;
    let stretch = [canvas.sx.hypot(canvas.ky), canvas.kx.hypot(canvas.sy)];
    let wanted = [0, 1].map(|axis: usize| (node_size[axis] * stretch[axis] - 0.01).ceil());
    let max_side = session.ctx.limits.max_texture_dimension_2d as f32;
    if wanted.iter().any(|side| *side > max_side) {
        let [width, height] = wanted;
        let diagnostic = CapabilityDiagnostic {
            code: "GpuSvgIconDownscaled".to_owned(),
            node_id: None,
            message: format!(
                "an SVG icon of {width}x{height} px was rasterized at the {max_side} px texture limit"
            ),
        };
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    }
    let [width, height] = wanted.map(|side| side.clamp(1.0, max_side) as u32);
    let image = session.with_reclaim(|s| {
        s.images.svg_icon(
            s.ctx,
            s.budget,
            tinted_svg,
            svg_size,
            (width, height),
            s.diagnostics,
        )
    })?;
    Ok(Some((quad, image)))
}

/// Draws an icon of `svg_size` user units scaled to `node_size`; `transform` maps into the scene.
pub fn draw_svg_icon(
    session: &mut GpuReplaySession<'_>,
    _draw: &mut DrawState,
    tinted_svg: &str,
    transform: Transform2D,
    svg_size: [f32; 2],
    node_size: [f32; 2],
) -> DesignResult<()> {
    let icon = svg_icon_image(session, tinted_svg, transform, svg_size, node_size)?;
    let Some((quad, image)) = icon else {
        return Ok(());
    };
    // Fractional offsets stay bilinear, which is how the CPU's vector edges fall on the pixel grid.
    let to_canvas = quad.image_to_canvas(&image);
    let aligned = !to_canvas.has_scale()
        && !to_canvas.has_skew()
        && to_canvas.tx.fract() == 0.0
        && to_canvas.ty.fract() == 0.0;
    quad.fill(session, image, aligned, BlendMode::Normal, 1.0)
}

/// Stretches `image` over `node_size`; `transform` maps into the scene.
pub fn draw_inline_image(
    session: &mut GpuReplaySession<'_>,
    _draw: &mut DrawState,
    image: &InlineImage,
    transform: Transform2D,
    node_size: [f32; 2],
    blend_mode: BlendMode,
    opacity: f32,
) -> DesignResult<()> {
    if opacity <= 0.0 {
        return Ok(());
    }
    let Some(quad) = ImageQuad::new(session, transform, node_size)? else {
        return Ok(());
    };
    let image = session.with_reclaim(|s| s.images.inline_image(s.ctx, s.budget, image))?;
    let nearest = samples_nearest(quad.image_to_canvas(&image));
    quad.fill(session, image, nearest, blend_mode, opacity)
}

/// Unclipped `[x0, y0, x1, y1]` of what `source` itself covers in current-frame pixels, or `None` when it cannot cover any.
pub fn source_canvas_bounds(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    source: &EffectSource,
) -> DesignResult<Option<[f64; 4]>> {
    match *source {
        EffectSource::Path {
            path, transform, ..
        }
        | EffectSource::RoundRect {
            path, transform, ..
        }
        | EffectSource::SpreadPath {
            path, transform, ..
        } => {
            let canvas_ts = session.canvas_ts(transform)?;
            Ok(canvas_path_bounds(path_data(dl, path)?.cubic(), &canvas_ts))
        }
        EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. } => {
            let bounds = boolean_extent(session, dl, id)?;
            Ok(
                bounds
                    .map(|PixelRect { min, max }| [min[0], min[1], max[0], max[1]].map(f64::from)),
            )
        }
    }
}

/// Unclipped 1x `R8Unorm` coverage of `region`, with `source` moved by `offset` pixels, which Booleans round to whole ones; charges its work, never syncs clips or touches the current frame, `None` when empty.
pub fn rasterize_source_alpha_mask(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    source: &EffectSource,
    region: MaskRegion,
    offset: [f64; 2],
) -> DesignResult<Option<PooledTexture>> {
    match *source {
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
        }
        | EffectSource::SpreadPath {
            path,
            fill_rule,
            transform,
            ..
        } => {
            let path = path_data(dl, path)?;
            let mask_ts = session.canvas_ts(transform)?.moved(offset);
            let mask_ts = mask_ts.cropped_at(region.origin);
            rasterize_path(session, path, fill_rule, &mask_ts, region.size)
        }
        EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. } => {
            let offset = offset.map(|v| v.round() as i32);
            let target = PixelRect::of_region(region);
            let wanted = target.shifted(offset.map(i32::saturating_neg));
            let Some(coverage) = boolean_coverage(session, draw, dl, id, wanted)? else {
                return Ok(None);
            };
            average_coverage(session, coverage, target, offset)
        }
    }
}

/// The unclipped samples of a Boolean, right at least in `region`, and the pixel they start at; `None` when it covers none there.
pub(in crate::raster::gpu) fn boolean_samples(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    id: BooleanId,
    region: Region,
) -> DesignResult<Option<(wgpu::TextureView, [i32; 2])>> {
    let coverage = boolean_coverage(session, draw, dl, id, PixelRect::of(region))?;
    Ok(coverage.map(|found| (view(&found.mask), found.area.min)))
}

/// The unclipped samples of a Boolean, 0 or 1 in each, over the whole current frame; `None` when it covers none.
pub fn boolean_over_frame(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    id: BooleanId,
) -> DesignResult<Option<PooledTexture>> {
    let frame = PixelRect::of(Region::full(session.current_frame()?.size));
    moved_boolean(session, dl, id, frame, [0.0; 2])
}

/// Pixels of `region` that [`rasterize_source_alpha_mask`] fills with 255 for `source` moved by `offset`, as far as is cheap to know.
pub fn source_opaque_core(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    source: &EffectSource,
    region: MaskRegion,
    offset: [f64; 2],
) -> DesignResult<Option<FrameArea>> {
    let (EffectSource::Path {
        path,
        fill_rule,
        transform,
    }
    | EffectSource::RoundRect {
        path,
        fill_rule,
        transform,
        ..
    }
    | EffectSource::SpreadPath {
        path,
        fill_rule,
        transform,
        ..
    }) = *source
    else {
        return Ok(None);
    };
    let path = path_data(dl, path)?;
    let mask_ts = session.canvas_ts(transform)?.moved(offset);
    let mask_ts = mask_ts.cropped_at(region.origin);
    opaque_core(session, path, fill_rule, &mask_ts, region.size)
}
