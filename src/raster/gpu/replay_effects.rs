//! Layers, masks, shadows and blurs; each function charges its work, acquires and uploads before opening a pass, and syncs the target frame's clips over the area it composites to.

#[cfg(all(test, not(target_arch = "wasm32")))]
mod accounting_tests;
mod blur;
mod canvas;
mod cells;
mod composite;
mod passes;
mod shadows;
mod tent;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

pub use blur::run_exact_or_pyramid_blur;
pub(super) use blur::{MIN_SIGMA, blur_reach, blur_support, is_large_blur};
use blur::{add_blurred_delta, blur_seen};
pub(super) use canvas::CanvasPipelines;
use canvas::{canvas_area, canvas_behind};
use composite::{composite_image, lerp_into_path, overwrite_region, seed_frame};
pub(super) use passes::Region;
use passes::{
    composite_pass, copy_region, copy_resolved, layer_region, needed_region, region_uniform,
    view_of,
};
pub use shadows::{draw_drop_shadow, draw_inner_shadow};
pub(super) use tent::TentPipelines;

use super::device::{PoolTextureFormat, PooledTexture};
use super::pack::{
    COMPOSITE_MODE_LAYER_LERP, COMPOSITE_MODE_MASK_APPLY, COMPOSITE_MODE_MASK_EXTRACT,
    COMPOSITE_MODE_PASSTHROUGH_LERP, CompositeUniform,
};
use super::replay::path_data;
use super::replay_draw::{DrawState, source_canvas_bounds};
use super::replay_state::{FrameArea, GpuReplaySession, internal};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba, MaskKind, Transform2D};
use crate::raster::display_list::{BgBlurSpec, DisplayList, EffectSource, PathFillRule, PathId};
use crate::raster::effects::clamp_effect_sigma;
use crate::raster::halo::BACKDROP_FILL_RADIUS;

/// Flag of `fs_mask_extract`.
const EXTRACT_LUMINANCE: u32 = 1;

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
#[derive(Debug)]
pub struct LayerStack {
    /// Open frames below these layers, the root frame of the display list included.
    below: usize,
    open: Vec<Layer>,
}

impl LayerStack {
    /// For a list that is replayed into the last of `frames` open frames.
    pub fn above(frames: usize) -> Self {
        Self {
            below: frames,
            open: Vec::new(),
        }
    }

    /// Index of the root frame of the display list.
    fn root_frame(&self) -> usize {
        self.below.saturating_sub(1)
    }

    /// Whether the open frame `index` started as a copy of the one below it, as every frame without a layer did.
    fn continues_parent(&self, index: usize) -> bool {
        let layer = index
            .checked_sub(self.below)
            .and_then(|at| self.open.get(at));
        matches!(layer, None | Some(Layer::PassThrough { .. }))
    }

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
    /// Texels of the canvas that the layer has to hold; `None` keeps all that lie in the frame below.
    pub needed: Option<FrameArea>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassThroughLayer {
    pub opacity: f32,
    pub layer_blur_radius: Option<f32>,
    pub max_bg_blur_radius: f32,
    pub roi_scene_bounds: Option<[f32; 4]>,
    /// As in [`IsolatedLayer`].
    pub needed: Option<FrameArea>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskGroup {
    pub kind: MaskKind,
    pub vector_mask: Option<(PathId, PathFillRule, Transform2D)>,
    /// As in [`IsolatedLayer`].
    pub needed: Option<FrameArea>,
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

/// [`push_layer_frame`] over the part `region` of what would be `whole` without cropping.
fn push_cropped_frame(
    session: &mut GpuReplaySession<'_>,
    region: Region,
    whole: Region,
) -> DesignResult<()> {
    push_layer_frame(session, region)?;
    session.current_frame_mut()?.whole = whole.seen_from(region.min);
    Ok(())
}

/// Opens a frame over `region` of the current one, cropped from `whole`, that starts with those pixels, copied to `snapshot`.
fn push_snapshot_frame(
    session: &mut GpuReplaySession<'_>,
    region: Region,
    whole: Region,
    snapshot: &PooledTexture,
) -> DesignResult<()> {
    push_cropped_frame(session, region, whole)?;
    seed_frame(session, &view_of(snapshot))
}

/// Resolves and closes the current frame; returns its pixels and where they lie in the parent frame.
fn pop_layer_frame(session: &mut GpuReplaySession<'_>) -> DesignResult<(PooledTexture, Region)> {
    session.resolve_current_frame()?;
    let child = session.pop_target_frame()?;
    let [px, py] = session.current_frame()?.origin.map(i64::from);
    let ([x, y], [width, height]) = (child.origin.map(i64::from), child.size.map(i64::from));
    let min = [x - px, y - py];
    let max = [min[0] + width, min[1] + height];
    Ok((child.into_resolved()?, Region { min, max }))
}

/// Returns `false`, with nothing opened, when the layer is off-canvas; the dispatcher then jumps past its pop.
pub fn push_isolated_layer(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
    layer: IsolatedLayer<'_>,
) -> DesignResult<bool> {
    let radius = layer.layer_blur_radius.unwrap_or(0.0);
    let sigma = clamp_effect_sigma(radius, session.eff_scale);
    let (region, whole) = if layer.bg_blurs.is_empty() {
        let whole = match layer_region(session, layer.bounds_hint, 2 + blur_reach(sigma))? {
            Some(whole) => whole,
            None if layer.skip_off_canvas => return Ok(false),
            None => Region::full([1; 2]),
        };
        let region = needed_region(session, whole, layer.needed)?;
        (region.on_blur_grid(whole, sigma), whole)
    } else {
        // The lerp over a blurred backdrop reads layer and target texels alike, so it needs the whole frame.
        let frame = session.current_frame()?;
        (Region::full(frame.size), frame.whole)
    };
    push_cropped_frame(session, region, whole)?;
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
    let seen = session.visible_area(region.min, region.max)?;
    let layer = match seen {
        Some(seen) => {
            let seen = Region::of(seen).within(region);
            blur_seen(session, layer, sigma, seen, None)?
        }
        None => layer,
    };
    if blend_mode == BlendMode::Normal {
        if let Some(backdrop) = blurred_backdrop(session, draw, layers, dl, &bg_blurs)? {
            return lerp_layer_over_backdrop(session, &layer, backdrop, opacity);
        }
    } else {
        for spec in &bg_blurs {
            apply_background_blur(session, draw, layers, dl, spec, opacity)?;
        }
    }
    composite_image(session, &layer, region.origin(), opacity, blend_mode)
}

/// Current frame's pixels with every blur applied, over the union of their regions; `None` without an effect.
fn blurred_backdrop(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &LayerStack,
    dl: &DisplayList,
    blurs: &[BgBlurSpec],
) -> DesignResult<Option<(PooledTexture, Region)>> {
    let mut covered: Option<Region> = None;
    for spec in blurs {
        if let Some((region, _)) = bg_blur_region(session, dl, spec)? {
            covered = Some(covered.map_or(region, |all| all.union(region)));
        }
    }
    let Some(whole) = covered else {
        return Ok(None);
    };
    // Outside of the frame nothing is needed, but its pixels are lerped as they are with every blur in it.
    let frame = Region::full(session.current_frame()?.size);
    let region = whole.intersect(frame).unwrap_or(Region::full([1; 2]));
    // The caller lerps the whole frame from what is resolved here.
    session.resolve_current_frame()?;
    let snapshot = copy_resolved(session, region)?;
    push_snapshot_frame(session, region, whole, &snapshot)?;
    drop(snapshot);
    for spec in blurs {
        apply_background_blur(session, draw, layers, dl, spec, 1.0)?;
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
    let (_, resolved) = frame.resolved()?;
    let (resolved, msaa) = (resolved.clone(), frame.samples().clone());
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
    let Some(whole) = layer_region(session, layer.roi_scene_bounds, pad)? else {
        return Ok(false);
    };
    let region = needed_region(session, whole, layer.needed)?;
    let snapshot = copy_region(session, region)?;
    push_snapshot_frame(session, region, whole, &snapshot)?;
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
    let whole = session.current_frame()?.whole;
    let region = needed_region(session, whole, group.needed)?;
    push_cropped_frame(session, region, whole)?;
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
            let whole = session.current_frame()?.whole;
            push_cropped_frame(session, region, whole)?;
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

/// Pixels a background blur reads if nothing is cropped, which is the box of its path, and its sigma; `None` when it changes nothing.
fn bg_blur_region(
    session: &GpuReplaySession<'_>,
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
    let bounds = source_canvas_bounds(session, dl, &source)?;
    let limit = session.current_frame()?.whole;
    let region = bounds.and_then(|b| Region::around(b, [0.0; 2], 0, limit));
    Ok(region.map(|region| (region, sigma)))
}

/// Shows the blurred canvas behind the current frame inside the path, under the active clips.
pub fn apply_background_blur(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &LayerStack,
    dl: &DisplayList,
    spec: &BgBlurSpec,
    opacity: f32,
) -> DesignResult<()> {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return Ok(());
    }
    let Some((whole, sigma)) = bg_blur_region(session, dl, spec)? else {
        return Ok(());
    };
    let Some(seen) = session.visible_area(whole.min, whole.max)? else {
        return Ok(());
    };
    let canvas_ts = session.canvas_ts(spec.transform)?;
    let flat = session.flatten(path_data(dl, spec.path)?, spec.fill_rule, &canvas_ts)?;
    if flat.is_empty() {
        return Ok(());
    }
    // The plan has every frame hold all that the pixels which matter read, so the others need no blur.
    let Some(held) = canvas_area(session, layers)? else {
        return Ok(());
    };
    let Some(seen) = Region::of(seen).intersect(held) else {
        return Ok(());
    };
    let fill = clamp_effect_sigma(BACKDROP_FILL_RADIUS, session.eff_scale);
    let reach = i64::from(blur_support(sigma) + blur_support(fill));
    let read = held.intersect(seen.widened([reach; 2]));
    let read = read.and_then(|read| read.intersect(whole)).unwrap_or(seen);
    let region = read.on_blur_grid(whole, sigma);
    let canvas = canvas_behind(session, draw, layers, dl, region, whole)?;
    let blurred = blur_seen(session, canvas, sigma, seen.within(region), None)?;
    lerp_into_path(session, &flat, spec.fill_rule, region, &blurred, opacity)
}
