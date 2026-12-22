//! Layers, masks, shadows and blurs; each function charges its work, acquires and uploads before opening a pass, and syncs the target frame's clips over the area it composites to.

#[cfg(all(test, not(target_arch = "wasm32")))]
mod accounting_tests;
mod passes;

use std::sync::Arc;

pub(super) use passes::blur_reach;
pub use passes::run_exact_or_pyramid_blur;
use passes::{
    MIN_SIGMA, Region, add_blurred_delta, composite_image, composite_pass, copy_resolved,
    inner_shadow_region, inverted_mask, layer_region, lerp_into_path, overwrite_region,
    region_uniform, spread_mask, view_of,
};

use super::device::{PoolTextureFormat, PooledTexture};
use super::pack::{
    COMPOSITE_MODE_LAYER_LERP, COMPOSITE_MODE_MASK_APPLY, COMPOSITE_MODE_MASK_EXTRACT,
    COMPOSITE_MODE_PASSTHROUGH_LERP, COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform,
};
use super::replay::path_data;
use super::replay_draw::{
    DrawState, MaskRegion, rasterize_source_alpha_mask, source_canvas_bounds,
};
use super::replay_state::{GpuReplaySession, internal};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba, MaskKind, Transform2D};
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, EffectSource, PathData, PathFillRule, PathId,
};
use crate::raster::effects::{clamp_effect_sigma, scaled_effect_i64};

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
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassThroughLayer {
    pub opacity: f32,
    pub layer_blur_radius: Option<f32>,
    pub max_bg_blur_radius: f32,
    pub roi_scene_bounds: Option<[f32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskGroup {
    pub kind: MaskKind,
    pub vector_mask: Option<(PathId, PathFillRule, Transform2D)>,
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

/// Opens a frame over `region` that starts with the current frame's pixels, and returns those.
fn push_snapshot_frame(
    session: &mut GpuReplaySession<'_>,
    region: Region,
) -> DesignResult<PooledTexture> {
    session.resolve_current_frame()?;
    let snapshot = copy_resolved(session, region)?;
    push_layer_frame(session, region)?;
    let pixels = view_of(&snapshot);
    overwrite_region(session, Region::full(region.size()), &pixels, &pixels)?;
    Ok(snapshot)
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
    drop(push_snapshot_frame(session, region)?);
    for spec in blurs {
        apply_background_blur(session, draw, dl, spec, 1.0)?;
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
    let snapshot = push_snapshot_frame(session, region)?;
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
    _draw: &mut DrawState,
    layers: &mut LayerStack,
    dl: &DisplayList,
    group: MaskGroup,
) -> DesignResult<()> {
    let layer = match (group.kind, group.vector_mask) {
        (MaskKind::Vector, mask) => {
            let flat = match mask {
                Some((path, rule, transform)) => {
                    let canvas_ts = session.canvas_ts(transform)?;
                    session.flatten(path_data(dl, path)?, rule, &canvas_ts)?
                }
                // An empty clip rejects every sample, like the CPU's blank mask.
                None => {
                    let (path, rule) = (PathData::empty(), PathFillRule::NonZero);
                    session.flatten(&path, rule, &Transform2D::identity())?
                }
            };
            session.push_clip(Arc::new(flat), false)?;
            Layer::VectorMask
        }
        (kind, None) => Layer::MaskSource(kind),
        (kind, Some(_)) => {
            return Err(internal(format!(
                "PushMaskGroup carries a vector mask for a {kind:?} mask"
            )));
        }
    };
    let size = session.current_frame()?.size;
    push_layer_frame(session, Region::full(size))?;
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
            let coverage = extract_mask(session, kind)?;
            let size = session.current_frame()?.size;
            push_layer_frame(session, Region::full(size))?;
            Some(coverage)
        }
        _ => return Err(unbalanced(command)),
    };
    layers.open.push(Layer::MaskContent { coverage });
    Ok(())
}

/// Closes the mask source frame and reduces it to `R8Unorm` coverage.
fn extract_mask(session: &mut GpuReplaySession<'_>, kind: MaskKind) -> DesignResult<PooledTexture> {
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
    composite_pass(session, pipeline, format, size, uniform, textures)
}

/// Composites the masked content into the parent, under the parent's clips.
pub fn pop_mask_group(
    session: &mut GpuReplaySession<'_>,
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
        return session.pop_clip();
    };
    let pipeline = &session.pipes.mask_apply_1x;
    let uniform = region_uniform(COMPOSITE_MODE_MASK_APPLY, [0; 2], size, size);
    let (content_view, coverage_view) = (view_of(&content), view_of(&coverage));
    let textures = [Some(&content_view), Some(&coverage_view), None];
    let masked = composite_pass(session, pipeline, RGBA8, size, uniform, textures)?;
    composite_image(session, &masked, origin, 1.0, BlendMode::Normal)
}

/// Pixels a background blur reads, and its sigma; `None` when it changes nothing.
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
    let (pad, size) = (blur_reach(sigma) + 1, session.current_frame()?.size);
    let region = bounds.and_then(|b| Region::around(b, [0.0; 2], i64::from(pad), size));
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
    session.resolve_current_frame()?;
    let backdrop = copy_resolved(session, region)?;
    let blurred = run_exact_or_pyramid_blur(session, backdrop, sigma)?;
    lerp_into_path(session, &flat, spec.fill_rule, region, &blurred, opacity)
}

/// Blur sigma, spread and offset of a shadow in pixels; Booleans move by whole pixels, as on the CPU.
fn shadow_pixels(
    session: &GpuReplaySession<'_>,
    shadow: &Shadow,
) -> DesignResult<(f32, i64, [f64; 2])> {
    let (scale, [width, height]) = (session.eff_scale, session.current_frame()?.size);
    let sigma = clamp_effect_sigma(shadow.radius, scale);
    let spread = scaled_effect_i64(shadow.spread, scale, i64::from(width.max(height)));
    let limit = MAX_EFFECT_OFFSET_PX as f64;
    let offset = shadow.offset.map(|v| match shadow.source {
        EffectSource::Boolean(_) => scaled_effect_i64(v, scale, MAX_EFFECT_OFFSET_PX) as f64,
        EffectSource::Path { .. } if v.is_finite() && scale.is_finite() => {
            (f64::from(v) * f64::from(scale)).clamp(-limit, limit)
        }
        EffectSource::Path { .. } => 0.0,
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
    let source = &shadow.source;
    let (sigma, spread, offset) = shadow_pixels(session, &shadow)?;
    let Some(bounds) = source_canvas_bounds(session, draw, dl, source)? else {
        return Ok(());
    };
    let pad = i64::from(blur_reach(sigma)) + spread.saturating_abs() + 2;
    let size = session.current_frame()?.size;
    let Some(region) = Region::around(bounds, offset, pad, size) else {
        return Ok(());
    };
    let Some(moved) = source_mask(session, draw, dl, source, region, offset)? else {
        return Ok(());
    };
    let hard = spread_mask(session, moved, spread as i32)?;
    let coverage = run_exact_or_pyramid_blur(session, hard, sigma)?;
    let shape = if show_behind_node {
        None
    } else {
        source_mask(session, draw, dl, source, region, [0.0; 2])?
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
    let source = &shadow.source;
    let (sigma, spread, offset) = shadow_pixels(session, &shadow)?;
    let Some(bounds) = source_canvas_bounds(session, draw, dl, source)? else {
        return Ok(());
    };
    let size = session.current_frame()?.size;
    let Some(region) = inner_shadow_region(source, bounds, size) else {
        return Ok(());
    };
    let Some(shape) = source_mask(session, draw, dl, source, region, [0.0; 2])? else {
        return Ok(());
    };
    let moved = source_mask(session, draw, dl, source, region, offset)?;
    let outside = inverted_mask(session, region.size(), moved)?;
    let hard = spread_mask(session, outside, spread as i32)?;
    let coverage = run_exact_or_pyramid_blur(session, hard, sigma)?;
    let shape = Some((shape, SHADOW_KEEP_INSIDE_SHAPE));
    composite_shadow(session, &shadow, region, &coverage, shape)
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

    use super::super::GpuWorkTracker;
    use super::super::device::{GpuContext, TexturePool};
    use super::super::images::GpuImageCache;
    use super::super::pipelines::GpuPipelines;
    use super::super::readback::{ensure_healthy, gpu_or_skip, readback_texture_rgba_blocking};
    use super::super::replay::{
        GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
    };
    use super::super::replay_state::GpuReplayInputs;
    use super::passes::acquire_1x;
    use super::*;
    use crate::ir::{BooleanOp, CapabilityDiagnostic};
    use crate::limits::{MAX_RENDER_EDGE, RequestMemoryBudget};
    use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
    use crate::raster::display_list::{
        BooleanExpr, BooleanId, DisplayListBuilder, PaintCmd, ResolvedPaint,
    };
    use crate::raster::paint::{color_to_skia, gaussian_blur_pixmap};
    use crate::traits::AssetLookup;

    const MIB: usize = 1024 * 1024;
    const SIZE: [u32; 2] = [48, 40];
    const RULE: PathFillRule = PathFillRule::NonZero;
    const WHITE: ColorRgba = rgba(1.0, 1.0, 1.0, 1.0);
    const RED: ColorRgba = rgba(0.9, 0.2, 0.1, 1.0);
    const BLUE: ColorRgba = rgba(0.1, 0.3, 0.8, 0.6);
    /// Pixel-aligned `[x, y, w, h]` of `PathId(0)`, `(1)` and `(2)`, so that both rasterizers cover alike.
    const RECTS: [[f32; 4]; 3] = [
        [0.0, 0.0, 48.0, 40.0],
        [6.0, 4.0, 24.0, 20.0],
        [20.0, 14.0, 28.0, 26.0],
    ];
    const ALL: PathId = PathId(0);
    const LEFT: PathId = PathId(1);
    const RIGHT: PathId = PathId(2);

    const fn rgba(r: f32, g: f32, b: f32, a: f32) -> ColorRgba {
        ColorRgba { r, g, b, a }
    }

    struct NoAssets;

    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    struct Rig {
        ctx: GpuContext,
        pipes: GpuPipelines,
        pool: TexturePool,
        images: GpuImageCache,
        budget: RequestMemoryBudget,
    }

    impl Rig {
        fn new(test: &str) -> Option<Self> {
            let ctx = gpu_or_skip(test)?;
            Some(Self {
                pipes: GpuPipelines::new(&ctx.device),
                pool: TexturePool::new(&ctx),
                images: GpuImageCache::new(&ctx),
                budget: RequestMemoryBudget::new(8 * MIB),
                ctx,
            })
        }

        /// Blurs `source` with at most `cap` texel operations.
        fn blur(
            &mut self,
            source: &Pixmap,
            sigma: f32,
            cap: u64,
        ) -> DesignResult<(Vec<u8>, Vec<CapabilityDiagnostic>)> {
            let (vram, mut found) = (self.ctx.vram_budget(), Vec::new());
            let mut session = GpuReplaySession::new(GpuReplayInputs {
                ctx: &self.ctx,
                pipes: &self.pipes,
                vram,
                pool: &mut self.pool,
                images: &mut self.images,
                assets: &NoAssets,
                budget: &self.budget,
                diagnostics: &mut found,
                viewport_ts: Transform2D::identity(),
                eff_scale: 1.0,
                target_size: SIZE,
            })?;
            session.work = GpuWorkTracker::with_caps(100, cap);
            let (width, height) = (source.width(), source.height());
            let texture = acquire_1x(&mut session, RGBA8, [width, height])?;
            let layout = wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: None,
            };
            let (target, extent) = (texture.texture().as_image_copy(), texture.texture().size());
            let queue = &session.ctx.queue;
            queue.write_texture(target, source.data(), layout, extent);
            let blurred = run_exact_or_pyramid_blur(&mut session, texture, sigma)?;
            session.finish()?;
            let (texture, budget) = (blurred.texture(), &self.budget);
            let read = readback_texture_rgba_blocking(
                &self.ctx, vram, budget, texture, width, height, false,
            );
            read.map(|(bytes, _)| (bytes, found))
        }

        fn render(&mut self, dl: &DisplayList) -> (Vec<u8>, Vec<CapabilityDiagnostic>) {
            let resources = GpuReplayResources {
                ctx: &self.ctx,
                pipes: &self.pipes,
                pool: &mut self.pool,
                images: &mut self.images,
                assets: &NoAssets,
                budget: &self.budget,
            };
            let target = GpuReplayTarget {
                viewport_ts: Transform2D::identity(),
                eff_scale: 1.0,
                target_size: SIZE,
                background: Some(WHITE),
            };
            let mut found = Vec::new();
            let pixels = render_display_list_to_rgba_blocking(resources, dl, target, &mut found);
            (pixels.unwrap().0, found)
        }
    }

    fn cpu_render(dl: &DisplayList) -> Vec<u8> {
        let mut target = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
        target.fill(color_to_skia(WHITE, 1.0));
        let params = CpuReplayParams {
            viewport_ts: Transform::identity(),
            eff_scale: 1.0,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        let budget = RequestMemoryBudget::new(8 * MIB);
        CpuTinySkiaBackend::new(&NoAssets, budget)
            .replay_into_pixmap(dl, &mut target, params, &mut Vec::new())
            .unwrap();
        target.data().to_vec()
    }

    fn max_diff(actual: &[u8], expected: &[u8]) -> u8 {
        assert_eq!(actual.len(), expected.len());
        let diffs = actual.iter().zip(expected).map(|(a, b)| a.abs_diff(*b));
        diffs.max().unwrap()
    }

    /// Premultiplied noise with hard edges everywhere.
    fn noise(width: u32, height: u32) -> Pixmap {
        let mut pixmap = Pixmap::new(width, height).unwrap();
        let mut state = 0x9E37_79B9_u32;
        for pixel in pixmap.data_mut().as_chunks_mut::<4>().0 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, b, a] = state.to_be_bytes();
            pixel.copy_from_slice(&[r.min(a), g.min(a), b.min(a), a]);
        }
        pixmap
    }

    fn scene(commands: Vec<PaintCmd>) -> DisplayList {
        let budget = RequestMemoryBudget::new(MIB);
        let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
        for [x, y, w, h] in RECTS {
            let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
            builder.push_tiny_skia_path(&rect).unwrap();
        }
        let leaf = |path| BooleanExpr::Leaf {
            path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
        };
        let expr = BooleanExpr::Combine {
            op: BooleanOp::Subtract,
            children: vec![leaf(RIGHT), leaf(LEFT)],
        };
        builder.push_boolean(expr).unwrap();
        for cmd in [fill(LEFT, RED)].into_iter().chain(commands) {
            builder.push_cmd(cmd).unwrap();
        }
        builder.finish()
    }

    fn fill(path: PathId, color: ColorRgba) -> PaintCmd {
        PaintCmd::FillPath {
            path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            node_size: [48.0, 40.0],
            paint: ResolvedPaint::Solid(color),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        }
    }

    fn blur_spec(path: PathId, radius: f32) -> BgBlurSpec {
        BgBlurSpec {
            path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            radius,
        }
    }

    fn sources() -> [EffectSource; 2] {
        let path = EffectSource::Path {
            path: RIGHT,
            fill_rule: RULE,
            transform: Transform2D::identity(),
        };
        [path, EffectSource::Boolean(BooleanId(0))]
    }

    fn drop_shadow(source: EffectSource, spread: f32, behind: bool, mode: BlendMode) -> PaintCmd {
        PaintCmd::DropShadow {
            source,
            color: BLUE,
            offset: [-4.0, -3.0],
            radius: 5.0,
            spread,
            show_behind_node: behind,
            blend_mode: mode,
        }
    }

    fn inner_shadow(source: EffectSource, spread: f32) -> PaintCmd {
        PaintCmd::InnerShadow {
            source,
            color: BLUE,
            offset: [3.0, 2.0],
            radius: 6.0,
            spread,
            blend_mode: BlendMode::Normal,
        }
    }

    fn isolated(blend_mode: BlendMode, blur: Option<f32>, bg_blurs: Vec<BgBlurSpec>) -> PaintCmd {
        PaintCmd::PushIsolatedLayer {
            opacity: 0.7,
            blend_mode,
            layer_blur_radius: blur,
            bg_blurs,
            bounds_hint: Some([20.0, 14.0, 48.0, 40.0]),
        }
    }

    fn pass_through(blur: Option<f32>) -> PaintCmd {
        PaintCmd::PushPassThroughLayer {
            opacity: 0.6,
            layer_blur_radius: blur,
            max_bg_blur_radius: 3.0,
            roi_scene_bounds: Some([20.0, 14.0, 48.0, 40.0]),
        }
    }

    fn masked(kind: MaskKind, vector: Option<PathId>) -> Vec<PaintCmd> {
        let vector_mask = vector.map(|path| (path, RULE, Transform2D::identity()));
        let mut commands = vec![PaintCmd::PushMaskGroup { kind, vector_mask }];
        if kind != MaskKind::Vector {
            commands.push(fill(RIGHT, BLUE));
        }
        commands.extend([
            PaintCmd::BeginMaskContent,
            fill(ALL, RED),
            PaintCmd::PopMaskGroup,
        ]);
        commands
    }

    #[test]
    fn gpu_effects_match_the_cpu_on_pixel_aligned_shapes() {
        let [path, boolean] = sources();
        let (normal, multiply) = (BlendMode::Normal, BlendMode::Multiply);
        let clip = PaintCmd::PushClip {
            path: LEFT,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            inverted: true,
        };
        let layer = |push, pop| vec![push, fill(RIGHT, BLUE), pop];
        let iso = |mode, blur, bg| layer(isolated(mode, blur, bg), PaintCmd::PopIsolatedLayer);
        let pass = |blur| layer(pass_through(blur), PaintCmd::PopPassThroughLayer);
        let bg = || vec![blur_spec(RIGHT, 6.0)];
        let mut clipped = vec![clip];
        clipped.extend(pass(Some(4.0)));
        clipped.extend(iso(normal, None, bg()));
        clipped.push(PaintCmd::PopClip);
        let scenes = [
            ("drop shadow", vec![drop_shadow(path, 2.0, false, normal)]),
            (
                "Boolean drop shadow",
                vec![drop_shadow(boolean, -1.0, true, multiply)],
            ),
            ("inner shadow", vec![inner_shadow(path, 1.0)]),
            ("Boolean inner shadow", vec![inner_shadow(boolean, -1.0)]),
            (
                "background blur",
                vec![PaintCmd::BackgroundBlur {
                    spec: blur_spec(RIGHT, 8.0),
                    opacity: 0.8,
                }],
            ),
            ("isolated", iso(normal, Some(4.0), Vec::new())),
            ("multiply over blur", iso(multiply, None, bg())),
            ("normal over blur", iso(normal, None, bg())),
            ("pass-through", pass(None)),
            ("blurred pass-through", pass(Some(4.0))),
            ("clipped layers", clipped),
            ("alpha mask", masked(MaskKind::Alpha, None)),
            ("luminance mask", masked(MaskKind::Luminance, None)),
            ("vector mask", masked(MaskKind::Vector, Some(RIGHT))),
            ("empty vector mask", masked(MaskKind::Vector, None)),
        ];
        let Some(mut rig) = Rig::new("gpu_effects_match_the_cpu") else {
            return;
        };
        let plain = rig.render(&scene(Vec::new())).0;
        for (name, commands) in scenes {
            let dl = scene(commands);
            let (pixels, found) = rig.render(&dl);
            let diff = max_diff(&pixels, &cpu_render(&dl));
            assert!(diff <= 3, "{name} differs from the CPU by {diff}");
            assert!(found.is_empty(), "{name}: {found:?}");
            assert_eq!(pixels == plain, name == "empty vector mask", "{name}");
            ensure_healthy(&rig.ctx).unwrap();
        }
    }

    #[test]
    fn gpu_blur_is_exact_until_the_cap_and_then_reports_the_approximation() {
        let Some(mut rig) = Rig::new("gpu_blur_is_exact_until_the_cap") else {
            return;
        };
        let source = noise(64, 61);
        let cpu = |sigma| {
            let mut blurred = source.clone();
            let budget = RequestMemoryBudget::new(MIB);
            gaussian_blur_pixmap(&mut blurred, sigma, &budget).unwrap();
            blurred.data().to_vec()
        };
        for sigma in [0.0, 0.3, 2.5, 24.0, 30.0, 100.0] {
            let (pixels, found) = rig.blur(&source, sigma, 10_000_000).unwrap();
            assert!(max_diff(&pixels, &cpu(sigma)) <= 1, "sigma {sigma}");
            assert!(found.is_empty(), "sigma {sigma}: {found:?}");
        }
        let (pixels, found) = rig.blur(&source, 30.0, 1_000_000).unwrap();
        let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(codes, ["GpuBlurApproximation"]);
        assert_eq!(pixels.len(), cpu(30.0).len());
        // On a uniform-border shape (without 0-vs-255 random noise at clamped corners), the
        // 1-level 2x pyramid stays within <= 3 of exact CPU Gaussian blur at sigma 30.
        let mut shape = Pixmap::new(64, 61).unwrap();
        for y in 16..45 {
            for x in 16..48 {
                let i = (y * 64 + x) * 4;
                shape.data_mut()[i..i + 4].copy_from_slice(&[200, 120, 40, 255]);
            }
        }
        let mut cpu_shape = shape.clone();
        gaussian_blur_pixmap(&mut cpu_shape, 30.0, &RequestMemoryBudget::new(MIB)).unwrap();
        let (gpu_shape, shape_found) = rig.blur(&shape, 30.0, 1_000_000).unwrap();
        assert!(max_diff(&gpu_shape, cpu_shape.data()) <= 3);
        let shape_codes: Vec<_> = shape_found.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(shape_codes, ["GpuBlurApproximation"]);
        assert!(matches!(
            rig.blur(&source, 24.0, 1_000_000),
            Err(DesignError::LimitExceeded {
                limit: "MAX_GPU_TEXEL_OPS",
                ..
            })
        ));
        ensure_healthy(&rig.ctx).unwrap();
    }

    #[test]
    fn inner_shadow_regions_keep_the_border_the_cpu_keeps() {
        let ([path, boolean], size) = (sources(), [48, 40]);
        let region = |source, bounds, size| {
            inner_shadow_region(source, bounds, size).map(|r| (r.origin(), r.size()))
        };
        let inside = [5.5, 6.0, 10.0, 12.5];
        assert_eq!(region(&path, inside, size), Some(([4, 5], [7, 9])));
        assert_eq!(region(&boolean, inside, size), Some(([4, 5], [7, 9])));
        let edge = [0.0, 0.0, 48.0, 40.0];
        assert_eq!(region(&path, edge, size), Some(([0, 0], [48, 40])));
        assert_eq!(region(&boolean, edge, size), Some(([-1, -1], [50, 42])));
        let outside = [60.0, 0.0, 70.0, 5.0];
        assert_eq!(region(&boolean, outside, size), None);
        let wide = MAX_RENDER_EDGE;
        let bounds = [0.0, 0.0, wide as f32, 4.0];
        let kept = Some(([0, -1], [wide, 6]));
        assert_eq!(region(&boolean, bounds, [wide, 40]), kept);
    }
}
