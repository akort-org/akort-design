//! Layers, masks, shadows and blurs; each function charges its work, acquires and uploads before opening a pass, and syncs the target frame's clips over the area it composites to.

#[cfg(all(test, not(target_arch = "wasm32")))]
mod accounting_tests;
mod blur;
mod passes;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

use std::sync::Arc;

pub(super) use blur::blur_reach;
pub use blur::run_exact_or_pyramid_blur;
use blur::{MIN_SIGMA, add_blurred_delta, blur_around};
use passes::{
    HoleSpread, Region, composite_image, composite_pass, copy_region, copy_resolved,
    crop_to_visible, duplicate, inner_shadow_region, inverted_mask, layer_over, layer_region,
    lerp_into_path, overwrite_region, region_uniform, spread_mask, spread_mask_in, texel_count,
    view_of,
};

use super::device::{PoolTextureFormat, PooledTexture};
use super::flatten::FlattenedPath;
use super::pack::{
    COMPOSITE_MODE_LAYER_LERP, COMPOSITE_MODE_MASK_APPLY, COMPOSITE_MODE_MASK_EXTRACT,
    COMPOSITE_MODE_PASSTHROUGH_LERP, COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform,
};
use super::replay::{boolean_expr, path_data};
use super::replay_draw::{
    DrawState, MaskRegion, rasterize_source_alpha_mask, source_canvas_bounds, source_opaque_core,
};
use super::replay_state::{FrameArea, GpuReplaySession, fills_area, internal};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, MaskKind, Transform2D};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, EffectSource, PathFillRule, PathId,
};
use crate::raster::effects::{clamp_effect_sigma, scaled_effect_i64};
use crate::raster::halo::{BACKDROP_FILL_DOUBLINGS, BACKDROP_FILL_RADIUS};
use crate::raster::push_diagnostic_dedup_into;

const MAX_EFFECT_OFFSET_PX: i64 = 1_000_000;
/// Most shapes of a Boolean, and so most clips at a time, that an inner shadow is clipped by per sample.
const MAX_SAMPLE_LEAVES: usize = 8;
/// Most disjoint cells of a Boolean, each of which composites the shadow once.
const MAX_SAMPLE_CELLS: usize = 4;
/// Flag of `fs_mask_extract`.
const EXTRACT_LUMINANCE: u32 = 1;
/// Flags of `fs_shadow_tint_knockout`.
const SHADOW_KNOCK_OUT_SHAPE: u32 = 1;
const SHADOW_KEEP_INSIDE_SHAPE: u32 = 2;

const RGBA8: PoolTextureFormat = PoolTextureFormat::Rgba8Unorm;

/// One open layer; every layer draws into a frame of its own.
#[derive(Debug)]
enum Layer {
    Isolated {
        opacity: f32,
        blend_mode: BlendMode,
        sigma: f32,
        bg_blurs: Vec<BgBlurSpec>,
    },
    PassThrough {
        opacity: f32,
        sigma: f32,
        /// Resolved parent pixels under the layer.
        snapshot: PooledTexture,
    },
    /// Alpha or luminance source, drawn until `BeginMaskContent`.
    MaskSource(MaskKind),
    /// Vector mask, already the parent's innermost clip but still waiting for `BeginMaskContent`.
    VectorMask,
    /// Masked content; without `coverage` the parent's innermost clip is the mask.
    MaskContent { coverage: Option<PooledTexture> },
}

/// Open layers of one replay, innermost last; private state of the effects lane.
#[derive(Debug, Default)]
pub struct LayerStack {
    open: Vec<Layer>,
}

impl LayerStack {
    /// Pops the innermost layer if all clips of its frame are closed.
    fn close(&mut self, session: &GpuReplaySession<'_>, command: &str) -> DesignResult<Layer> {
        let balanced = session.current_frame()?.clip_stack.is_empty();
        self.open
            .pop_if(|_| balanced)
            .ok_or_else(|| unbalanced(command))
    }

    /// Fails when the display list ended inside a layer.
    pub fn finish(self) -> DesignResult<()> {
        match self.open.len() {
            0 => Ok(()),
            open => Err(internal(format!(
                "unbalanced display list: {open} layers are still open"
            ))),
        }
    }
}

fn unbalanced(command: &str) -> DesignError {
    internal(format!(
        "unbalanced display list: {command} does not match the open layers and clips"
    ))
}

/// The dispatcher has checked every `bg_blurs` path; bounds are in scene units.
#[derive(Debug, Clone, Copy)]
pub struct IsolatedLayer<'c> {
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub layer_blur_radius: Option<f32>,
    pub bg_blurs: &'c [BgBlurSpec],
    pub bounds_hint: Option<[f32; 4]>,
    /// Otherwise an off-canvas layer is replayed into one pixel, for the sake of its diagnostics.
    pub skip_off_canvas: bool,
    /// Pixels to keep around the visible ones; `None` keeps the whole region.
    pub reach: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassThroughLayer {
    pub opacity: f32,
    pub layer_blur_radius: Option<f32>,
    pub max_bg_blur_radius: f32,
    pub roi_scene_bounds: Option<[f32; 4]>,
    /// As in [`IsolatedLayer`].
    pub reach: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskGroup {
    pub kind: MaskKind,
    pub vector_mask: Option<(PathId, PathFillRule, Transform2D)>,
    /// As in [`IsolatedLayer`].
    pub reach: Option<u32>,
}

/// `offset`, `radius` and `spread` are in scene units, still to be scaled by `eff_scale`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub source: EffectSource,
    pub color: ColorRgba,
    pub offset: [f32; 2],
    pub radius: f32,
    pub spread: f32,
    pub blend_mode: BlendMode,
}

/// Opens a transparent frame over `region` of the current one.
fn push_layer_frame(session: &mut GpuReplaySession<'_>, region: Region) -> DesignResult<()> {
    let ([px, py], [x, y]) = (session.current_frame()?.origin, region.origin());
    session.push_target_frame(region.size(), [px + x, py + y], wgpu::Color::TRANSPARENT)
}

/// Opens a frame over `region` of the current one that starts with those pixels, copied to `snapshot`.
fn push_snapshot_frame(
    session: &mut GpuReplaySession<'_>,
    region: Region,
    snapshot: &PooledTexture,
) -> DesignResult<()> {
    push_layer_frame(session, region)?;
    let pixels = view_of(snapshot);
    overwrite_region(session, Region::full(region.size()), &pixels, &pixels)
}

/// Resolves and closes the current frame; returns its pixels and where they lie in the parent frame.
fn pop_layer_frame(session: &mut GpuReplaySession<'_>) -> DesignResult<(PooledTexture, Region)> {
    session.resolve_current_frame()?;
    let child = session.pop_target_frame()?;
    let [px, py] = session.current_frame()?.origin.map(i64::from);
    let ([x, y], [width, height]) = (child.origin.map(i64::from), child.size.map(i64::from));
    let min = [x - px, y - py];
    let max = [min[0] + width, min[1] + height];
    Ok((child.resolve_1x, Region { min, max }))
}

/// Returns `false`, with nothing opened, when the layer is off-canvas; the dispatcher then jumps past its pop.
pub fn push_isolated_layer(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
    layer: IsolatedLayer<'_>,
) -> DesignResult<bool> {
    let radius = layer.layer_blur_radius.unwrap_or(0.0);
    let sigma = clamp_effect_sigma(radius, session.eff_scale);
    // The lerp over a blurred backdrop reads layer and target texels alike, so it needs the whole frame.
    let bounds = layer.bounds_hint.filter(|_| layer.bg_blurs.is_empty());
    let region = match layer_region(session, bounds, 2 + blur_reach(sigma))? {
        Some(region) => region,
        None if layer.skip_off_canvas => return Ok(false),
        None => Region::full([1; 2]),
    };
    let reach = layer.reach.filter(|_| layer.bg_blurs.is_empty());
    let region = crop_to_visible(session, region, reach)?;
    push_layer_frame(session, region)?;
    layers.open.push(Layer::Isolated {
        opacity: layer.opacity.clamp(0.0, 1.0),
        blend_mode: layer.blend_mode,
        sigma,
        bg_blurs: layer.bg_blurs.to_vec(),
    });
    Ok(true)
}

/// Blurs the layer, applies its background blurs to the parent and composites it there.
pub fn pop_isolated_layer(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &mut LayerStack,
    dl: &DisplayList,
) -> DesignResult<()> {
    let command = "PopIsolatedLayer";
    let Layer::Isolated {
        opacity,
        blend_mode,
        sigma,
        bg_blurs,
    } = layers.close(session, command)?
    else {
        return Err(unbalanced(command));
    };
    let (layer, region) = pop_layer_frame(session)?;
    if opacity <= 0.0 {
        return Ok(());
    }
    let layer = run_exact_or_pyramid_blur(session, layer, sigma)?;
    if blend_mode == BlendMode::Normal {
        if let Some(backdrop) = blurred_backdrop(session, draw, dl, &bg_blurs)? {
            return lerp_layer_over_backdrop(session, &layer, backdrop, opacity);
        }
    } else {
        for spec in &bg_blurs {
            apply_background_blur(session, draw, dl, spec, opacity)?;
        }
    }
    composite_image(session, &layer, region.origin(), opacity, blend_mode)
}

/// Current frame's pixels with every blur applied, over the union of their regions; `None` without an effect.
fn blurred_backdrop(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    blurs: &[BgBlurSpec],
) -> DesignResult<Option<(PooledTexture, Region)>> {
    let mut covered: Option<Region> = None;
    for spec in blurs {
        if let Some((region, _)) = bg_blur_region(session, draw, dl, spec)? {
            covered = Some(covered.map_or(region, |all| all.union(region)));
        }
    }
    let Some(region) = covered else {
        return Ok(None);
    };
    let frames = session.target_stack.len();
    // The caller lerps the whole frame from what is resolved here.
    session.resolve_current_frame()?;
    let snapshot = copy_resolved(session, region)?;
    push_snapshot_frame(session, region, &snapshot)?;
    drop(snapshot);
    for spec in blurs {
        blur_behind(session, draw, dl, spec, 1.0, frames)?;
    }
    pop_layer_frame(session).map(Some)
}

/// Lerps the current frame, still as last resolved, towards the full-frame `layer` over `backdrop`.
fn lerp_layer_over_backdrop(
    session: &mut GpuReplaySession<'_>,
    layer: &PooledTexture,
    (backdrop, region): (PooledTexture, Region),
    opacity: f32,
) -> DesignResult<()> {
    let (pipes, frame) = (session.pipes, session.current_frame()?);
    let target = frame.size;
    let (resolved, msaa) = (frame.resolve_view.clone(), frame.color_view.clone());
    let mode = COMPOSITE_MODE_LAYER_LERP;
    let uniform = CompositeUniform {
        opacity,
        ..region_uniform(mode, region.origin(), region.size(), target)
    };
    let (layer, blurred) = (view_of(layer), view_of(&backdrop));
    let textures = [Some(&layer), Some(&blurred), Some(&msaa)];
    let pipeline = &pipes.normal_bg_blur_lerp_1x;
    let result = composite_pass(session, pipeline, RGBA8, target, uniform, textures)?;
    overwrite_region(session, Region::full(target), &resolved, &view_of(&result))
}

/// Same result contract as [`push_isolated_layer`]; the layer starts as a copy of the parent's pixels.
pub fn push_passthrough_layer(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
    layer: PassThroughLayer,
) -> DesignResult<bool> {
    let radius = layer.layer_blur_radius.unwrap_or(0.0);
    let sigma = clamp_effect_sigma(radius, session.eff_scale);
    let bg_sigma = clamp_effect_sigma(layer.max_bg_blur_radius, session.eff_scale);
    let pad = blur_reach(sigma).max(blur_reach(bg_sigma)) + 4;
    let Some(region) = layer_region(session, layer.roi_scene_bounds, pad)? else {
        return Ok(false);
    };
    let region = crop_to_visible(session, region, layer.reach)?;
    let snapshot = copy_region(session, region)?;
    push_snapshot_frame(session, region, &snapshot)?;
    layers.open.push(Layer::PassThrough {
        opacity: layer.opacity.clamp(0.0, 1.0),
        sigma,
        snapshot,
    });
    Ok(true)
}

/// Lerps the parent towards the layer, blurring only the difference between the two.
pub fn pop_passthrough_layer(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
) -> DesignResult<()> {
    let command = "PopPassThroughLayer";
    let Layer::PassThrough {
        opacity,
        sigma,
        snapshot,
    } = layers.close(session, command)?
    else {
        return Err(unbalanced(command));
    };
    let (layer, region) = pop_layer_frame(session)?;
    if opacity <= 0.0 {
        return Ok(());
    }
    let base = view_of(&snapshot);
    let result = if sigma > MIN_SIGMA {
        add_blurred_delta(session, &layer, &snapshot, sigma, opacity)?
    } else {
        let (pipeline, size) = (&session.pipes.passthrough_lerp_1x, region.size());
        let uniform = CompositeUniform {
            opacity,
            ..region_uniform(COMPOSITE_MODE_PASSTHROUGH_LERP, [0; 2], size, size)
        };
        let layer = view_of(&layer);
        let textures = [Some(&layer), Some(&base), None];
        composite_pass(session, pipeline, RGBA8, size, uniform, textures)?
    };
    overwrite_region(session, region, &base, &view_of(&result))
}

/// Opens the mask source, or clips the parent by a vector mask whose path the dispatcher has checked.
pub fn push_mask_group(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &mut LayerStack,
    dl: &DisplayList,
    group: MaskGroup,
) -> DesignResult<()> {
    let layer = match (group.kind, group.vector_mask) {
        (MaskKind::Vector, mask) => {
            // Without a path every sample is rejected, like by the CPU's blank mask.
            draw.push_clip(session, dl, mask, false)?;
            Layer::VectorMask
        }
        (kind, None) => Layer::MaskSource(kind),
        (kind, Some(_)) => {
            return Err(internal(format!(
                "PushMaskGroup carries a vector mask for a {kind:?} mask"
            )));
        }
    };
    let frame = Region::full(session.current_frame()?.size);
    let region = crop_to_visible(session, frame, group.reach)?;
    push_layer_frame(session, region)?;
    layers.open.push(layer);
    Ok(())
}

/// Turns the drawn source into the mask, if there is one, and opens the content.
pub fn begin_mask_content(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
) -> DesignResult<()> {
    let command = "BeginMaskContent";
    let coverage = match layers.close(session, command)? {
        Layer::VectorMask => None,
        Layer::MaskSource(kind) => {
            let (coverage, region) = extract_mask(session, kind)?;
            push_layer_frame(session, region)?;
            Some(coverage)
        }
        _ => return Err(unbalanced(command)),
    };
    layers.open.push(Layer::MaskContent { coverage });
    Ok(())
}

/// Closes the mask source frame and reduces it to `R8Unorm` coverage of the returned region.
fn extract_mask(
    session: &mut GpuReplaySession<'_>,
    kind: MaskKind,
) -> DesignResult<(PooledTexture, Region)> {
    let (source, region) = pop_layer_frame(session)?;
    let (pipeline, size) = (&session.pipes.mask_extract_r8_1x, region.size());
    let luminance = kind == MaskKind::Luminance;
    let uniform = CompositeUniform {
        flags: if luminance { EXTRACT_LUMINANCE } else { 0 },
        ..region_uniform(COMPOSITE_MODE_MASK_EXTRACT, [0; 2], size, size)
    };
    let view = view_of(&source);
    let format = PoolTextureFormat::R8Unorm;
    let textures = [Some(&view), None, None];
    let coverage = composite_pass(session, pipeline, format, size, uniform, textures)?;
    Ok((coverage, region))
}

/// Composites the masked content into the parent, under the parent's clips.
pub fn pop_mask_group(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &mut LayerStack,
) -> DesignResult<()> {
    let command = "PopMaskGroup";
    let Layer::MaskContent { coverage } = layers.close(session, command)? else {
        return Err(unbalanced(command));
    };
    let (content, region) = pop_layer_frame(session)?;
    let (origin, size) = (region.origin(), region.size());
    let Some(coverage) = coverage else {
        composite_image(session, &content, origin, 1.0, BlendMode::Normal)?;
        return draw.pop_clip(session);
    };
    let pipeline = &session.pipes.mask_apply_1x;
    let uniform = region_uniform(COMPOSITE_MODE_MASK_APPLY, [0; 2], size, size);
    let (content_view, coverage_view) = (view_of(&content), view_of(&coverage));
    let textures = [Some(&content_view), Some(&coverage_view), None];
    let masked = composite_pass(session, pipeline, RGBA8, size, uniform, textures)?;
    composite_image(session, &masked, origin, 1.0, BlendMode::Normal)
}

/// Pixels a background blur reads, which is the box of its path, and its sigma; `None` when it changes nothing.
fn bg_blur_region(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    spec: &BgBlurSpec,
) -> DesignResult<Option<(Region, f32)>> {
    let sigma = clamp_effect_sigma(spec.radius, session.eff_scale);
    if sigma <= MIN_SIGMA {
        return Ok(None);
    }
    let source = EffectSource::Path {
        path: spec.path,
        fill_rule: spec.fill_rule,
        transform: spec.transform,
    };
    let bounds = source_canvas_bounds(session, draw, dl, &source)?;
    let size = session.current_frame()?.size;
    let region = bounds.and_then(|b| Region::around(b, [0.0; 2], 0, size));
    Ok(region.map(|region| (region, sigma)))
}

/// Blurs what the current frame shows inside the path, under the active clips.
pub fn apply_background_blur(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    spec: &BgBlurSpec,
    opacity: f32,
) -> DesignResult<()> {
    let frames = session.target_stack.len();
    blur_behind(session, draw, dl, spec, opacity, frames)
}

/// [`apply_background_blur`] that sees only what the clips of the last of `frames` open frames leave.
fn blur_behind(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    spec: &BgBlurSpec,
    opacity: f32,
    frames: usize,
) -> DesignResult<()> {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return Ok(());
    }
    let Some((region, sigma)) = bg_blur_region(session, draw, dl, spec)? else {
        return Ok(());
    };
    let canvas_ts = session.canvas_ts(spec.transform)?;
    let flat = session.flatten(path_data(dl, spec.path)?, spec.fill_rule, &canvas_ts)?;
    if flat.is_empty() {
        return Ok(());
    }
    let backdrop = copy_region(session, region)?;
    let backdrop = clip_backdrop(session, draw, dl, backdrop, region, frames)?;
    let backdrop = fill_backdrop(session, backdrop)?;
    let blurred = run_exact_or_pyramid_blur(session, backdrop, sigma)?;
    lerp_into_path(session, &flat, spec.fill_rule, region, &blurred, opacity)
}

/// Hides the pixels of `region` that the clips of the last of `frames` open frames cut off.
fn clip_backdrop(
    session: &mut GpuReplaySession<'_>,
    draw: &DrawState,
    dl: &DisplayList,
    backdrop: PooledTexture,
    region: Region,
    frames: usize,
) -> DesignResult<PooledTexture> {
    let area = FrameArea {
        min: region.min.map(|v| v as u32),
        max: region.max.map(|v| v as u32),
    };
    let mut cutting = Vec::new();
    for clip in draw.clips_of(frames) {
        if clip.inverted || !fills_area(&clip.flatten(session, dl)?, area) {
            cutting.push(clip);
        }
    }
    if cutting.is_empty() {
        return Ok(backdrop);
    }
    push_layer_frame(session, region)?;
    for clip in &cutting {
        let flat = clip.flatten(session, dl)?;
        session.push_clip(Arc::new(flat), clip.inverted)?;
    }
    composite_image(session, &backdrop, [0; 2], 1.0, BlendMode::Normal)?;
    for _ in &cutting {
        session.pop_clip()?;
    }
    let (clipped, _) = pop_layer_frame(session)?;
    Ok(clipped)
}

/// Closes the holes in the backdrop from its surroundings, in the same steps as the CPU.
fn fill_backdrop(
    session: &mut GpuReplaySession<'_>,
    backdrop: PooledTexture,
) -> DesignResult<PooledTexture> {
    let sigma = clamp_effect_sigma(BACKDROP_FILL_RADIUS, session.eff_scale);
    let wide = duplicate(session, &backdrop)?;
    let mut fill = run_exact_or_pyramid_blur(session, wide, sigma)?;
    for _ in 0..BACKDROP_FILL_DOUBLINGS {
        fill = layer_over(session, &fill, &fill)?;
    }
    layer_over(session, &backdrop, &fill)
}

/// Blur sigma, spread and offset of a shadow in pixels; Booleans move by whole pixels, as on the CPU.
fn shadow_pixels(session: &GpuReplaySession<'_>, shadow: &Shadow) -> (f32, i64, [f64; 2]) {
    // Not the frame's size, because a cropped layer may be smaller than the spread.
    let (scale, [width, height]) = (session.eff_scale, session.target_size);
    let sigma = clamp_effect_sigma(shadow.radius, scale);
    let spread = shadow.source.kernel_spread(shadow.spread);
    let spread = scaled_effect_i64(spread, scale, i64::from(width.max(height)));
    let limit = MAX_EFFECT_OFFSET_PX as f64;
    let offset = shadow.offset.map(|v| match shadow.source {
        EffectSource::Boolean(_) => scaled_effect_i64(v, scale, MAX_EFFECT_OFFSET_PX) as f64,
        _ if v.is_finite() && scale.is_finite() => {
            (f64::from(v) * f64::from(scale)).clamp(-limit, limit)
        }
        EffectSource::Path { .. } | EffectSource::SpreadPath { .. } => 0.0,
    });
    (sigma, spread, offset)
}

fn source_mask(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    source: &EffectSource,
    region: Region,
    offset: [f64; 2],
) -> DesignResult<Option<PooledTexture>> {
    let area = MaskRegion {
        origin: region.origin(),
        size: region.size(),
    };
    rasterize_source_alpha_mask(session, draw, dl, source, area, offset.map(|v| v as f32))
}

/// Composites the shadow under the active clips; its coverage itself is unclipped.
pub fn draw_drop_shadow(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    shadow: Shadow,
    show_behind_node: bool,
) -> DesignResult<()> {
    let (cast, own) = shadow.source.cast_and_own();
    let (sigma, spread, offset) = shadow_pixels(session, &shadow);
    let Some(bounds) = source_canvas_bounds(session, draw, dl, &cast)? else {
        return Ok(());
    };
    let pad = i64::from(blur_reach(sigma)) + spread.saturating_abs() + 2;
    let size = session.current_frame()?.size;
    let Some(region) = Region::around(bounds, offset, pad, size) else {
        return Ok(());
    };
    let Some(moved) = source_mask(session, draw, dl, &cast, region, offset)? else {
        return Ok(());
    };
    let hard = spread_mask(session, moved, spread as i32)?;
    // Behind an opaque shape the knock-out removes whatever the blur leaves.
    let hidden = if show_behind_node || sigma <= MIN_SIGMA {
        None
    } else {
        let area = MaskRegion {
            origin: region.origin(),
            size: region.size(),
        };
        source_opaque_core(session, dl, &own, area, [0.0; 2])?
    };
    let coverage = blur_around(session, hard, sigma, hidden)?;
    let shape = if show_behind_node {
        None
    } else {
        source_mask(session, draw, dl, &own, region, [0.0; 2])?
    };
    let shape = shape.map(|shape| (shape, SHADOW_KNOCK_OUT_SHAPE));
    let tinted = tint_shadow(session, shadow.color, region, (&coverage, region), shape)?;
    composite_image(session, &tinted, region.origin(), 1.0, shadow.blend_mode)
}

/// Same contract as [`draw_drop_shadow`].
///
/// A sample inside an outline holds the content alone, so outlines clip their shadow per sample; scaling it by pixel coverage lets the content show through at the edges, which is reported for the Booleans that need too many clips.
pub fn draw_inner_shadow(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    shadow: Shadow,
) -> DesignResult<()> {
    let (cast, own) = shadow.source.cast_and_own();
    let kernel = shadow_pixels(session, &shadow);
    let Some(bounds) = source_canvas_bounds(session, draw, dl, &own)? else {
        return Ok(());
    };
    let size = session.current_frame()?.size;
    let Some(region) = Region::around(bounds, [0.0; 2], 0, size) else {
        return Ok(());
    };
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let region = Region::full(size).part(visible);
    let cells = sample_cells(session, dl, &own)?;
    let (sigma, spread, offset) = kernel;
    let parts = if sigma <= MIN_SIGMA && spread == 0 {
        hard_inner_shadow_parts(session, dl, &cast, region, offset)?
    } else {
        vec![region]
    };
    for region in parts {
        let (coverage, work) = inner_shadow_coverage(session, draw, dl, &cast, region, kernel)?;
        let coverage = (&coverage, work);
        if let Some(cells) = &cells {
            let tinted = tint_shadow(session, shadow.color, region, coverage, None)?;
            composite_inside(session, &tinted, region, shadow.blend_mode, cells)?;
            continue;
        }
        let Some(shape) = source_mask(session, draw, dl, &own, work, [0.0; 2])? else {
            continue;
        };
        let shape = Some((shape, SHADOW_KEEP_INSIDE_SHAPE));
        let tinted = tint_shadow(session, shadow.color, region, coverage, shape)?;
        composite_image(session, &tinted, region.origin(), 1.0, shadow.blend_mode)?;
    }
    Ok(())
}

/// Blurred coverage around the spread hole `cast`, right in `own`, and the region it lies over; `own` may still stick out of the shape.
fn inner_shadow_coverage(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    cast: &EffectSource,
    own: Region,
    (sigma, spread, offset): (f32, i64, [f64; 2]),
) -> DesignResult<(PooledTexture, Region)> {
    let bounds = source_canvas_bounds(session, draw, dl, cast)?;
    let hole = bounds.map(|bounds| Region::moved(bounds, offset));
    let reach = if sigma <= MIN_SIGMA {
        0
    } else {
        i64::from(blur_reach(sigma)) + 1
    };
    let work = inner_shadow_region(own, hole, reach, spread);
    let work = cut_to_texture_limit(session, work, own);
    let hole = hole.filter(|hole| hole.intersect(work).is_some());
    let mask = match hole {
        Some(_) => source_mask(session, draw, dl, cast, work, offset)?,
        None => None,
    };
    let (Some(hole), Some(mask)) = (hole, mask) else {
        // Shadow everywhere, which neither spread nor blur changes.
        return Ok((inverted_mask(session, own.size(), None, None)?, own));
    };
    // A core is known to stay opaque only when the hole grows.
    let core = if spread < 0 {
        let area = MaskRegion {
            origin: work.origin(),
            size: work.size(),
        };
        source_opaque_core(session, dl, cast, area, offset.map(|v| v as f32))?
    } else {
        None
    };
    let hole = HoleSpread {
        work,
        hole,
        grow: (-spread).max(0),
        core,
    };
    // Spreading the hole the other way equals spreading its inverse, but needs only the pixels near it.
    let areas = |axis, reached| hole.areas(axis, reached);
    let mask = spread_mask_in(session, mask, -(spread as i32), areas)?;
    let hard = inverted_mask(session, work.size(), Some(mask), hole.opaque())?;
    let around = FrameArea::full(work.size()).around(own.within(work));
    let unseen = around
        .into_iter()
        .max_by_key(|band| texel_count(band.size()));
    Ok((blur_around(session, hard, sigma, unseen)?, work))
}

/// `work`, cut back to `own` along each axis on which no texture is long enough, and then reported.
fn cut_to_texture_limit(session: &mut GpuReplaySession<'_>, work: Region, own: Region) -> Region {
    let (max, size) = (session.ctx.limits.max_texture_dimension_2d, work.size());
    let mut cut = work;
    for (axis, side) in size.into_iter().enumerate() {
        if side > max {
            (cut.min[axis], cut.max[axis]) = (own.min[axis], own.max[axis]);
        }
    }
    if cut != work {
        let ([width, height], [cut_width, cut_height]) = (size, cut.size());
        let diagnostic = CapabilityDiagnostic {
            code: "InnerShadowRegionClipped".to_owned(),
            node_id: None,
            message: format!(
                "inner shadow needs a {width}x{height}px work area, over the GPU limit of {max}px per side; computed within {cut_width}x{cut_height}px, so its edges may be wrong"
            ),
        };
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    }
    cut
}

/// One outline that a sample has to lie in, or outside of when `inverted`.
#[derive(Debug, Clone)]
struct SampleClip {
    outline: Arc<FlattenedPath>,
    inverted: bool,
}

/// Samples that pass every clip; without a clip these are all samples.
type SampleCell = Vec<SampleClip>;

/// Disjoint cells that make up the inside and the outside of a shape; `None` for more than [`MAX_SAMPLE_CELLS`].
#[derive(Debug)]
struct ShapeCells {
    inside: Option<Vec<SampleCell>>,
    outside: Option<Vec<SampleCell>>,
}

impl ShapeCells {
    fn of(outline: FlattenedPath) -> Self {
        if outline.is_empty() {
            return Self {
                inside: Some(Vec::new()),
                outside: Some(vec![Vec::new()]),
            };
        }
        let outline = Arc::new(outline);
        let cell = |inverted| {
            let outline = Arc::clone(&outline);
            Some(vec![vec![SampleClip { outline, inverted }]])
        };
        Self {
            inside: cell(false),
            outside: cell(true),
        }
    }

    fn combine(self, op: BooleanOp, next: &Self) -> Self {
        let (inside, outside) = (&self.inside, &self.outside);
        let (inside, outside) = match op {
            BooleanOp::Union => (
                either(self.inside.clone(), both(outside, &next.inside)),
                both(outside, &next.outside),
            ),
            BooleanOp::Intersect => (
                both(inside, &next.inside),
                either(self.outside.clone(), both(inside, &next.outside)),
            ),
            BooleanOp::Subtract => (
                both(inside, &next.outside),
                either(self.outside.clone(), both(inside, &next.inside)),
            ),
            BooleanOp::Exclude => (
                either(both(inside, &next.outside), both(outside, &next.inside)),
                either(both(inside, &next.inside), both(outside, &next.outside)),
            ),
        };
        Self { inside, outside }
    }
}

/// Cells of two disjoint sets of samples together.
fn either(a: Option<Vec<SampleCell>>, b: Option<Vec<SampleCell>>) -> Option<Vec<SampleCell>> {
    let mut cells = a?;
    cells.extend(b?);
    (cells.len() <= MAX_SAMPLE_CELLS).then_some(cells)
}

/// Cells of the samples that two sets share.
fn both(a: &Option<Vec<SampleCell>>, b: &Option<Vec<SampleCell>>) -> Option<Vec<SampleCell>> {
    let (a, b) = (a.as_ref()?, b.as_ref()?);
    if a.len() * b.len() > MAX_SAMPLE_CELLS {
        return None;
    }
    let pairs = a.iter().flat_map(|a| b.iter().map(move |b| (a, b)));
    Some(pairs.map(|(a, b)| [&a[..], &b[..]].concat()).collect())
}

/// Disjoint cells that together cover `own` in the current frame; `None`, which is reported, for a Boolean over the caps.
fn sample_cells(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    own: &EffectSource,
) -> DesignResult<Option<Vec<SampleCell>>> {
    let id = match *own {
        EffectSource::Path {
            path,
            fill_rule,
            transform,
        }
        | EffectSource::SpreadPath {
            path,
            fill_rule,
            transform,
            ..
        } => {
            let canvas_ts = session.canvas_ts(transform)?;
            let flat = session.flatten(path_data(dl, path)?, fill_rule, &canvas_ts)?;
            return Ok(ShapeCells::of(flat).inside);
        }
        EffectSource::Boolean(id) => id,
    };
    let expr = boolean_expr(dl, id)?;
    let leaves = leaf_count(expr);
    if leaves <= MAX_SAMPLE_LEAVES {
        // Without any path there is no sample to shade.
        let Some(shape) = boolean_cells(session, dl, expr)? else {
            return Ok(Some(Vec::new()));
        };
        if shape.inside.is_some() {
            return Ok(shape.inside);
        }
    }
    let diagnostic = CapabilityDiagnostic {
        code: "InnerShadowSampleClipFallback".to_owned(),
        node_id: None,
        message: format!(
            "inner shadow of a Boolean of {leaves} shapes needs more than {MAX_SAMPLE_LEAVES} clips or {MAX_SAMPLE_CELLS} disjoint parts; it is scaled by pixel coverage instead, so the content may show through at its edges"
        ),
    };
    push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    Ok(None)
}

fn leaf_count(expr: &BooleanExpr) -> usize {
    match expr {
        BooleanExpr::Leaf { .. } => 1,
        BooleanExpr::Combine { children, .. } => children.iter().map(leaf_count).sum(),
    }
}

/// Folds like the Boolean's coverage mask, which also skips operands without a path; `None` when all are.
fn boolean_cells(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    expr: &BooleanExpr,
) -> DesignResult<Option<ShapeCells>> {
    let (op, children) = match expr {
        BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        } => {
            let path = path_data(dl, *path)?;
            if path.to_tiny_skia_path().is_none() {
                return Ok(None);
            }
            let canvas_ts = session.canvas_ts(*transform)?;
            let flat = session.flatten(path, *fill_rule, &canvas_ts)?;
            return Ok(Some(ShapeCells::of(flat)));
        }
        BooleanExpr::Combine { op, children } => (*op, children),
    };
    let mut total: Option<ShapeCells> = None;
    for child in children {
        let Some(next) = boolean_cells(session, dl, child)? else {
            continue;
        };
        total = Some(match total {
            None => next,
            Some(total) => total.combine(op, &next),
        });
    }
    Ok(total)
}

/// Composites the `image` of `region` once into every sample of the disjoint `cells`, under the active clips.
fn composite_inside(
    session: &mut GpuReplaySession<'_>,
    image: &PooledTexture,
    region: Region,
    blend_mode: BlendMode,
    cells: &[SampleCell],
) -> DesignResult<()> {
    for cell in cells {
        for clip in cell {
            session.push_clip(Arc::clone(&clip.outline), clip.inverted)?;
        }
        composite_image(session, image, region.origin(), 1.0, blend_mode)?;
        for _ in cell {
            session.pop_clip()?;
        }
    }
    Ok(())
}

/// Disjoint parts of `region` outside of which an unblurred inner shadow has no ink, because the moved shape is opaque there.
fn hard_inner_shadow_parts(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    cast: &EffectSource,
    region: Region,
    offset: [f64; 2],
) -> DesignResult<Vec<Region>> {
    let area = MaskRegion {
        origin: region.origin(),
        size: region.size(),
    };
    let moved = offset.map(|v| v as f32);
    let Some(core) = source_opaque_core(session, dl, cast, area, moved)? else {
        return Ok(vec![region]);
    };
    let parts = FrameArea::full(region.size()).around(core);
    let left: u64 = parts.iter().map(|part| texel_count(part.size())).sum();
    // Each part takes draws of its own, which only a large saving pays for.
    if left > texel_count(region.size()) / 2 {
        return Ok(vec![region]);
    }
    Ok(parts.into_iter().map(|part| region.part(part)).collect())
}

/// Pixels of `region` tinted by the coverage over its `grid`, combined with the unmoved shape on the same grid as its flag says.
fn tint_shadow(
    session: &mut GpuReplaySession<'_>,
    color: ColorRgba,
    region: Region,
    (coverage, grid): (&PooledTexture, Region),
    shape: Option<(PooledTexture, u32)>,
) -> DesignResult<PooledTexture> {
    let (pipeline, size) = (
        &session.pipes.shadow_tint_knockout_replace_1x,
        region.size(),
    );
    let ColorRgba { r, g, b, a } = color;
    let offset = [0, 1].map(|axis: usize| (grid.min[axis] - region.min[axis]) as i32);
    let mode = COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT;
    let uniform = CompositeUniform {
        color: [r, g, b, a],
        flags: shape.as_ref().map_or(0, |(_, flags)| *flags),
        ..region_uniform(mode, offset, grid.size(), size)
    };
    let shape_view = shape.as_ref().map(|(shape, _)| view_of(shape));
    let coverage = view_of(coverage);
    let textures = [Some(&coverage), shape_view.as_ref(), None];
    composite_pass(session, pipeline, RGBA8, size, uniform, textures)
}
