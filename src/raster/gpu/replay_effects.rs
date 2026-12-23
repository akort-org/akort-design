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
    Region, composite_image, composite_pass, copy_region, copy_resolved, crop_to_visible,
    duplicate, inner_shadow_region, inverted_mask, layer_over, layer_region, lerp_into_path,
    overwrite_region, region_uniform, spread_mask, texel_count, view_of,
};

use super::device::{PoolTextureFormat, PooledTexture};
use super::pack::{
    COMPOSITE_MODE_LAYER_LERP, COMPOSITE_MODE_MASK_APPLY, COMPOSITE_MODE_MASK_EXTRACT,
    COMPOSITE_MODE_PASSTHROUGH_LERP, COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform,
};
use super::replay::path_data;
use super::replay_draw::{
    DrawState, MaskRegion, rasterize_source_alpha_mask, source_canvas_bounds, source_opaque_core,
};
use super::replay_state::{FrameArea, GpuReplaySession, fills_area, internal};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba, MaskKind, Transform2D};
use crate::raster::display_list::{BgBlurSpec, DisplayList, EffectSource, PathFillRule, PathId};
use crate::raster::effects::{clamp_effect_sigma, scaled_effect_i64};
use crate::raster::halo::{BACKDROP_FILL_DOUBLINGS, BACKDROP_FILL_RADIUS};

const MAX_EFFECT_OFFSET_PX: i64 = 1_000_000;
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
fn shadow_pixels(
    session: &GpuReplaySession<'_>,
    shadow: &Shadow,
) -> DesignResult<(f32, i64, [f64; 2])> {
    let (scale, [width, height]) = (session.eff_scale, session.current_frame()?.size);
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
    Ok((sigma, spread, offset))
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
    let (sigma, spread, offset) = shadow_pixels(session, &shadow)?;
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
    composite_shadow(session, &shadow, region, &coverage, shape)
}

/// Same contract as [`draw_drop_shadow`].
pub fn draw_inner_shadow(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    shadow: Shadow,
) -> DesignResult<()> {
    let (cast, own) = shadow.source.cast_and_own();
    let (sigma, spread, offset) = shadow_pixels(session, &shadow)?;
    let Some(bounds) = source_canvas_bounds(session, draw, dl, &own)? else {
        return Ok(());
    };
    let size = session.current_frame()?.size;
    let Some(region) = inner_shadow_region(&own, bounds, size) else {
        return Ok(());
    };
    let parts = if sigma <= MIN_SIGMA && spread == 0 {
        hard_inner_shadow_parts(session, dl, &cast, region, offset)?
    } else {
        vec![region]
    };
    for region in parts {
        let Some(shape) = source_mask(session, draw, dl, &own, region, [0.0; 2])? else {
            continue;
        };
        let moved = source_mask(session, draw, dl, &cast, region, offset)?;
        let outside = inverted_mask(session, region.size(), moved)?;
        let hard = spread_mask(session, outside, spread as i32)?;
        let coverage = run_exact_or_pyramid_blur(session, hard, sigma)?;
        let shape = Some((shape, SHADOW_KEEP_INSIDE_SHAPE));
        composite_shadow(session, &shadow, region, &coverage, shape)?;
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

/// Tints `coverage` of `region`, combined with the unmoved shape as its flag says, and composites it.
fn composite_shadow(
    session: &mut GpuReplaySession<'_>,
    shadow: &Shadow,
    region: Region,
    coverage: &PooledTexture,
    shape: Option<(PooledTexture, u32)>,
) -> DesignResult<()> {
    let (pipeline, size) = (
        &session.pipes.shadow_tint_knockout_replace_1x,
        region.size(),
    );
    let ColorRgba { r, g, b, a } = shadow.color;
    let uniform = CompositeUniform {
        color: [r, g, b, a],
        flags: shape.as_ref().map_or(0, |(_, flags)| *flags),
        ..region_uniform(COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, [0; 2], size, size)
    };
    let shape_view = shape.as_ref().map(|(shape, _)| view_of(shape));
    let coverage = view_of(coverage);
    let textures = [Some(&coverage), shape_view.as_ref(), None];
    let tinted = composite_pass(session, pipeline, RGBA8, size, uniform, textures)?;
    composite_image(session, &tinted, region.origin(), 1.0, shadow.blend_mode)
}
