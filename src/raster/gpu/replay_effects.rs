//! Layers, masks, shadows and blurs; each function charges its work, acquires and uploads before opening a pass, and syncs the target frame's clips over the area it composites to.

#[cfg(all(test, not(target_arch = "wasm32")))]
mod accounting_tests;
mod canvas;
mod cells;
mod composite;
mod glass;
mod lattice;
mod layers;
mod noise;
mod passes;
mod picture;
mod progressive;
mod redrawn;
mod refract;
mod refract_mask;
mod shadows;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod slice_parity_tests;
mod tent;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
mod turned_glass;

pub(super) use canvas::CanvasPipelines;
pub(super) use glass::GlassPipelines;
pub use glass::apply_background_blur;
use glass::glass_region;
pub(super) use lattice::LatticePipelines;
pub(super) use layers::LayerPipelines;
use layers::{LayerBlend, LayerPixels, draw_layer, extract_mask, seed_frame};
pub(super) use noise::NoisePipelines;
pub use noise::{apply_noise, draw_textured_layer};
pub(super) use passes::{Region, pass_radii};
use passes::{layer_region, needed_region};
pub(super) use picture::PicturePipelines;
pub use picture::draw_blurred_layer;
pub(super) use progressive::ProgressivePipelines;
pub(in crate::raster::gpu) use progressive::draw_progressive_blurred_layer;
pub(super) use refract::RefractPipelines;
pub use refract::apply_glass;
pub use shadows::{draw_drop_shadow, draw_inner_shadow, report_undrawn_shadow};
pub(super) use tent::TentPipelines;

use super::device::PoolTextureFormat;
use super::replay_draw::DrawState;
use super::replay_state::{FrameArea, GpuReplaySession, TargetFrame, internal};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ColorRgba, MaskKind, Transform2D};
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, EffectSource, PaintCmd, PathFillRule, PathId, ProgressiveBlurSpec,
    TextureSpec,
};
use crate::raster::effects::{
    CanvasPage, FADED_LAYER_PAD, bg_blur_canvas_read_pad_px, isolated_layer_blur_px,
};
use crate::raster::exact::tent::TentKind;

/// Pixels that the frame of a mask group keeps around its source and content.
pub(super) const MASK_GROUP_PAD: u32 = 2;
const RGBA8: PoolTextureFormat = PoolTextureFormat::Rgba8Unorm;

/// One open layer; every layer draws into a frame of its own.
#[derive(Debug)]
enum Layer {
    Isolated {
        opacity: f32,
        blend_mode: BlendMode,
        bg_blurs: Vec<BgBlurSpec>,
        /// The command that opened it.
        push: usize,
    },
    PassThrough {
        opacity: f32,
    },
    /// Alpha or luminance source, drawn until `BeginMaskContent`.
    MaskSource {
        kind: MaskKind,
        /// Of the group, in pixels of the frame below, if nothing cropped it.
        whole: Region,
    },
    /// Vector mask, already the parent's innermost clip but still waiting for `BeginMaskContent`.
    VectorMask,
    /// Masked content; without `mask` the parent's innermost clip is the mask.
    MaskContent {
        mask: Option<LayerPixels>,
    },
}

/// Open layers of one replay, innermost last; private state of the effects lane.
#[derive(Debug)]
pub struct LayerStack {
    /// Open frames below these layers, the root frame of the display list included.
    below: usize,
    /// Whether all of it is the content of a layer blur.
    is_blurred: bool,
    open: Vec<Layer>,
}

impl LayerStack {
    /// For commands that are replayed into the last of `frames` open frames, which holds a layer that `is_blurred` or their root.
    pub fn above(frames: usize, is_blurred: bool) -> Self {
        Self {
            below: frames,
            is_blurred,
            open: Vec::new(),
        }
    }

    /// Whether what is drawn now goes through a layer that does more to it than to hold it.
    pub(super) fn alters(&self) -> bool {
        let is_plain = self.open.iter().all(|layer| match layer {
            Layer::Isolated {
                opacity,
                blend_mode: BlendMode::Normal | BlendMode::PassThrough,
                bg_blurs,
                ..
            } => *opacity >= 1.0 && bg_blurs.is_empty(),
            _ => false,
        });
        self.is_blurred || !is_plain
    }

    /// Whether all of it is the content of a layer blur.
    pub(super) fn is_blurred(&self) -> bool {
        self.is_blurred
    }

    /// The page behind the list; the content of a blurred layer sees none, and gaps in it stay.
    fn page<'d>(&self, dl: &'d DisplayList) -> (Option<&'d DisplayList>, CanvasPage) {
        if self.is_blurred {
            return (None, CanvasPage::Translucent);
        }
        let underlay = dl.underlay.as_deref();
        (underlay, CanvasPage::of(underlay))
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
    /// Index of its command.
    pub push: usize,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    /// By which its content reaches further; [`draw_blurred_layer`] blurs it.
    pub blur_radius: f32,
    /// Progressive layer blur on this layer, if any.
    pub progressive_blur: Option<ProgressiveBlurSpec>,
    /// `TEXTURE` (`GRAIN`) displacement on this layer, if any.
    pub texture_spec: Option<TextureSpec>,
    pub bg_blurs: &'c [BgBlurSpec],
    pub bounds_hint: Option<[f32; 4]>,
    /// Texels of the canvas that the layer has to hold; `None` keeps all that lie in the frame below.
    pub needed: Option<FrameArea>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassThroughLayer {
    pub opacity: f32,
    pub roi_scene_bounds: Option<[f32; 4]>,
    /// As in [`IsolatedLayer`].
    pub needed: Option<FrameArea>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskGroup {
    pub kind: MaskKind,
    pub vector_mask: Option<(PathId, PathFillRule, Transform2D)>,
    /// Of source and content, in scene units; `None` keeps the whole frame below.
    pub bounds_hint: Option<[f32; 4]>,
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
    pub is_layered: bool,
}

impl Shadow {
    /// The shadow that `cmd` draws and on which side of its shape; `None` for other commands.
    pub fn of(cmd: &PaintCmd) -> Option<(Self, TentKind)> {
        let (kind, is_layered) = match cmd {
            PaintCmd::DropShadow { is_layered, .. } => (TentKind::Drop, *is_layered),
            _ => (TentKind::Inner, false),
        };
        let (PaintCmd::DropShadow {
            source,
            color,
            offset,
            radius,
            spread,
            blend_mode,
            ..
        }
        | PaintCmd::InnerShadow {
            source,
            color,
            offset,
            radius,
            spread,
            blend_mode,
        }) = cmd
        else {
            return None;
        };
        let shadow = Self {
            source: *source,
            color: *color,
            offset: *offset,
            radius: *radius,
            spread: *spread,
            blend_mode: *blend_mode,
            is_layered,
        };
        Some((shadow, kind))
    }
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

/// [`push_cropped_frame`] that starts with the samples of the current frame.
fn push_seeded_frame(
    session: &mut GpuReplaySession<'_>,
    region: Region,
    whole: Region,
) -> DesignResult<()> {
    let parent = session.current_frame()?.samples().clone();
    push_cropped_frame(session, region, whole)?;
    seed_frame(session, &parent, region.origin())
}

/// Closes the current frame; returns its samples and where they lie in the parent frame.
fn pop_layer_samples(session: &mut GpuReplaySession<'_>) -> DesignResult<LayerPixels> {
    let child = session.pop_target_frame()?;
    let region = region_in_parent(session, &child)?;
    let (texture, _) = child.into_color();
    Ok(LayerPixels { texture, region })
}

fn region_in_parent(session: &GpuReplaySession<'_>, child: &TargetFrame) -> DesignResult<Region> {
    let [px, py] = session.current_frame()?.origin.map(i64::from);
    let ([x, y], [width, height]) = (child.origin.map(i64::from), child.size.map(i64::from));
    let min = [x - px, y - py];
    let max = [min[0] + width, min[1] + height];
    Ok(Region { min, max })
}

/// Returns `false`, with nothing opened, when the layer is off-canvas; the dispatcher then jumps past its pop.
pub fn push_isolated_layer(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
    layer: IsolatedLayer<'_>,
) -> DesignResult<bool> {
    let (region, whole) = if layer.bg_blurs.is_empty() {
        let blur_reach = isolated_layer_blur_px(
            session.look.kernel,
            (layer.blur_radius > 0.0).then_some(layer.blur_radius),
            layer.progressive_blur,
            session.eff_scale,
        );
        let tex_reach = layer
            .texture_spec
            .map_or(0, |spec| spec.output_reach_px(session.viewport_ts));
        let reach = blur_reach.saturating_add(tex_reach);
        let Some(whole) = layer_region(session, layer.bounds_hint, 2 + reach)? else {
            return Ok(false);
        };
        let region = needed_region(session, whole, layer.needed)?;
        (region, whole)
    } else {
        // The lerp over a blurred backdrop reads layer and target texels alike, so it needs the whole frame.
        let frame = session.current_frame()?;
        (Region::full(frame.size), frame.whole)
    };
    push_cropped_frame(session, region, whole)?;
    layers.open.push(Layer::Isolated {
        opacity: layer.opacity.clamp(0.0, 1.0),
        blend_mode: layer.blend_mode,
        bg_blurs: layer.bg_blurs.to_vec(),
        push: layer.push,
    });
    Ok(true)
}

/// Applies the background blurs of the layer to the parent and composites it there.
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
        bg_blurs,
        push: below,
    } = layers.close(session, command)?
    else {
        return Err(unbalanced(command));
    };
    let layer = pop_layer_samples(session)?;
    if opacity <= 0.0 {
        return Ok(());
    }
    if matches!(blend_mode, BlendMode::Normal | BlendMode::PassThrough) {
        if let Some(glass) = blurred_backdrop(session, draw, layers, dl, &bg_blurs, below)? {
            return draw_layer(session, &layer, opacity, LayerBlend::OverGlass(&glass));
        }
    } else {
        for (slot, spec) in bg_blurs.iter().enumerate() {
            let prog = dl.progressive_bg_blur(below, slot);
            apply_background_blur(
                session,
                draw,
                layers,
                dl,
                spec,
                prog,
                opacity,
                (below, true),
            )?;
        }
    }
    let blend = if blend_mode == BlendMode::PassThrough {
        LayerBlend::FadeOver
    } else {
        LayerBlend::Isolated(blend_mode)
    };
    draw_layer(session, &layer, opacity, blend)
}

/// Current frame's pixels with every blur applied, over the union of their read regions; `None` without an effect.
fn blurred_backdrop(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &LayerStack,
    dl: &DisplayList,
    blurs: &[BgBlurSpec],
    below: usize,
) -> DesignResult<Option<LayerPixels>> {
    let parent_whole = session.current_frame()?.whole;
    let mut covered: Option<Region> = None;
    for (slot, spec) in blurs.iter().enumerate() {
        let prog = dl.progressive_bg_blur(below, slot);
        if let Some(region) = glass_region(session, dl, spec, prog)? {
            let bounds = super::replay::path_data(dl, spec.path)?.bounds;
            let pad = bg_blur_canvas_read_pad_px(
                session.look.kernel,
                session.eff_scale,
                session.viewport_ts,
                spec.transform,
                bounds,
                spec.radius,
                prog,
            );
            let region = region
                .widened([pad; 2])
                .intersect(parent_whole)
                .unwrap_or(region);
            covered = Some(covered.map_or(region, |all| all.union(region)));
        }
    }
    let Some(whole) = covered else {
        return Ok(None);
    };
    // Outside of the frame nothing is needed.
    let frame = Region::full(session.current_frame()?.size);
    let Some(region) = whole.intersect(frame) else {
        return Ok(None);
    };
    push_seeded_frame(session, region, whole)?;
    for (slot, spec) in blurs.iter().enumerate() {
        let prog = dl.progressive_bg_blur(below, slot);
        apply_background_blur(session, draw, layers, dl, spec, prog, 1.0, (below, true))?;
    }
    pop_layer_samples(session).map(Some)
}

/// Same result contract as [`push_isolated_layer`]; the layer starts as a copy of the parent's pixels.
pub fn push_passthrough_layer(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
    layer: PassThroughLayer,
) -> DesignResult<bool> {
    let Some(whole) = layer_region(session, layer.roi_scene_bounds, FADED_LAYER_PAD)? else {
        return Ok(false);
    };
    let region = needed_region(session, whole, layer.needed)?;
    push_seeded_frame(session, region, whole)?;
    layers.open.push(Layer::PassThrough {
        opacity: layer.opacity.clamp(0.0, 1.0),
    });
    Ok(true)
}

/// Fades the parent towards the layer.
pub fn pop_passthrough_layer(
    session: &mut GpuReplaySession<'_>,
    layers: &mut LayerStack,
) -> DesignResult<()> {
    let command = "PopPassThroughLayer";
    let Layer::PassThrough { opacity } = layers.close(session, command)? else {
        return Err(unbalanced(command));
    };
    let layer = pop_layer_samples(session)?;
    if opacity <= 0.0 {
        return Ok(());
    }
    draw_layer(session, &layer, opacity, LayerBlend::Seeded)
}

/// Opens the mask source, or clips the parent by a vector mask whose path the dispatcher has checked.
pub fn push_mask_group(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &mut LayerStack,
    dl: &DisplayList,
    group: MaskGroup,
) -> DesignResult<()> {
    let whole = layer_region(session, group.bounds_hint, MASK_GROUP_PAD)?;
    let whole = whole.unwrap_or(Region::full([1; 2]));
    let region = needed_region(session, whole, group.needed)?;
    let layer = match (group.kind, group.vector_mask) {
        (MaskKind::Vector, mask) => {
            // Without a path every sample is rejected, like by the CPU's blank mask.
            draw.push_clip(session, dl, mask, false)?;
            Layer::VectorMask
        }
        (kind, None) => Layer::MaskSource { kind, whole },
        (kind, Some(_)) => {
            return Err(internal(format!(
                "PushMaskGroup carries a vector mask for a {kind:?} mask"
            )));
        }
    };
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
    let mask = match layers.close(session, command)? {
        Layer::VectorMask => None,
        Layer::MaskSource { kind, whole } => {
            let source = pop_layer_samples(session)?;
            let mask = extract_mask(session, source, kind)?;
            push_cropped_frame(session, mask.region, whole)?;
            Some(mask)
        }
        _ => return Err(unbalanced(command)),
    };
    layers.open.push(Layer::MaskContent { mask });
    Ok(())
}

/// Composites the masked content into the parent, under the parent's clips.
pub fn pop_mask_group(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &mut LayerStack,
) -> DesignResult<()> {
    let command = "PopMaskGroup";
    let Layer::MaskContent { mask } = layers.close(session, command)? else {
        return Err(unbalanced(command));
    };
    let content = pop_layer_samples(session)?;
    if let Some(mask) = mask {
        return draw_layer(session, &content, 1.0, LayerBlend::Masked(&mask));
    }
    let blend = LayerBlend::Isolated(BlendMode::Normal);
    draw_layer(session, &content, 1.0, blend)?;
    draw.pop_clip(session)
}
