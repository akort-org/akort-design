//! One forward walk over a display list: its layers, and the effects that read or compute texels beside those they show, as boxes on the whole canvas.

use std::ops::Range;

use super::super::device::PoolTextureFormat;
use super::super::pipelines::MSAA_SAMPLES;
use super::super::replay_effects::MASK_GROUP_PAD;
use super::super::replay_state::FrameArea;
use super::boxes::CommandBoxes;
use super::canvas::{Canvas, clip_box, grown, overlap, texels};
use crate::error::DesignResult;
use crate::ir::{BlendMode, MaskKind, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{BgBlurSpec, DisplayList, PaintCmd, ProgressiveBlurSpec};
use crate::raster::effects::{FADED_LAYER_PAD, isolated_layer_blur_px, progressive_blur_px};
use crate::raster::layer_bounds::LayerBounds;

/// Bytes per texel of the samples of a frame and of its depth-stencil.
fn drawn_bytes() -> u64 {
    let color = PoolTextureFormat::Rgba8Unorm.bytes_per_sample();
    let depth = PoolTextureFormat::Depth24PlusStencil8.bytes_per_sample();
    (color + depth) * u64::from(MSAA_SAMPLES)
}

/// Bytes per texel of the samples of a frame, of its depth-stencil and of the backdrop that its draws read, which almost every frame needs.
pub(super) fn frame_bytes() -> u64 {
    let color = PoolTextureFormat::Rgba8Unorm.bytes_per_sample();
    drawn_bytes() + color * u64::from(MSAA_SAMPLES)
}

/// Bytes per texel of finished pixels.
pub(super) fn pixel_bytes() -> u64 {
    PoolTextureFormat::Rgba8Unorm.bytes_per_sample()
}

/// Bytes per texel of drawing the coverage of a shape: its samples, their depth-stencil and their average, beside two more masks to combine it with.
pub(super) fn mask_bytes() -> u64 {
    let mask = PoolTextureFormat::R8Unorm.bytes_per_sample();
    let depth = PoolTextureFormat::Depth24PlusStencil8.bytes_per_sample();
    (mask + depth) * u64::from(MSAA_SAMPLES) + 3 * mask
}

/// Bytes per canvas texel for the two 4x-density (1024-cell/tile) ping-pong textures of a progressive blur.
pub(super) fn progressive_cells_bytes() -> u64 {
    let samples = PoolTextureFormat::Rgba8Unorm.bytes_per_sample() * u64::from(MSAA_SAMPLES);
    8 * samples
}

/// Bytes per texel of what a background blur opens for the canvas behind it: its samples and twice as many for the cells of the blur (4x per side-squared for progressive 1024-cell tiles), or the frames of the page behind an export if those take more.
fn backdrop_bytes(dl: &DisplayList) -> u64 {
    let samples = PoolTextureFormat::Rgba8Unorm.bytes_per_sample() * u64::from(MSAA_SAMPLES);
    let page = dl.underlay.as_deref();
    let page = page.map_or(0, |page| (1 + deepest_layer(page)) * frame_bytes());
    let cells = if !dl.has_progressive_bg_blurs() {
        3 * samples
    } else {
        samples + progressive_cells_bytes()
    };
    page.max(cells)
}

/// Most layers that are open at a time.
fn deepest_layer(dl: &DisplayList) -> u64 {
    let (mut open, mut deepest) = (0_u64, 0);
    for cmd in &dl.commands {
        if opens_layer(cmd) {
            open += 1;
            deepest = deepest.max(open);
        } else if closes_layer(cmd) {
            open = open.saturating_sub(1);
        }
    }
    deepest
}

/// Bytes of the finished pixels behind so many canvas texels of a 2x frame.
pub(super) fn output_bytes(canvas_texels: u64) -> u64 {
    canvas_texels / 4 * PoolTextureFormat::Rgba8Unorm.bytes_per_sample()
}

/// Bytes of a whole 2x frame without layers and backdrop, which every way of drawing it at once needs.
pub(in crate::raster::gpu) fn bare_frame_bytes(size: [u32; 2]) -> u64 {
    let texels = texels(FrameArea::full(size));
    texels
        .saturating_mul(drawn_bytes())
        .saturating_add(output_bytes(texels))
}

/// Peak VRAM of one redrawn glass tile (`<= 2n x 2n` picture with nested backdrop layers + `n x 2n` half + `n x n` blurred).
fn glass_tile_bytes(dl: &DisplayList, n_cap: u32) -> u64 {
    let samples = PoolTextureFormat::Rgba8Unorm.bytes_per_sample() * u64::from(MSAA_SAMPLES);
    let n = u64::from(n_cap);
    let side = 2 * n;
    let underlay_depth = dl.underlay.as_deref().map_or(0, deepest_layer);
    let backdrop_depth = deepest_layer(dl).max(underlay_depth);
    let has_masks = |list: &DisplayList| {
        list.commands.iter().any(|cmd| {
            matches!(
                cmd,
                PaintCmd::DropShadow { .. }
                    | PaintCmd::InnerShadow { .. }
                    | PaintCmd::FillBoolean { .. }
                    | PaintCmd::StrokeBoolean { .. }
            )
        })
    };
    let masks = if has_masks(dl) || dl.underlay.as_deref().is_some_and(has_masks) {
        mask_bytes()
    } else {
        0
    };
    let picture = (side * side).saturating_mul(
        frame_bytes()
            .saturating_mul(1 + backdrop_depth)
            .saturating_add(masks),
    );
    let blur = (n * side + n * n).saturating_mul(samples);
    picture.saturating_add(blur)
}

/// An upper bound of what the whole canvas needs that takes nothing but the nesting of the layers.
pub(in crate::raster::gpu) fn whole_frame_bound(dl: &DisplayList, size: [u32; 2]) -> u64 {
    let mut effects = 0_u64;
    let mut glass_tile = 0_u64;
    let mut isolated_blurred: Vec<bool> = Vec::new();
    for (at, cmd) in dl.commands.iter().enumerate() {
        match cmd {
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius,
                bg_blurs,
                ..
            } => {
                isolated_blurred.push(layer_blur_radius.is_some_and(|r| r.is_finite() && r > 0.0));
                if !bg_blurs.is_empty() {
                    effects = effects.max(frame_bytes() + backdrop_bytes(dl));
                }
                if dl.progressive_layer_blur(at).is_some() {
                    effects = effects.max(progressive_cells_bytes());
                }
                if dl.texture_layer(at).is_some() {
                    effects = effects.max(frame_bytes() + pixel_bytes());
                }
            }
            PaintCmd::PopIsolatedLayer => {
                isolated_blurred.pop();
            }
            PaintCmd::BackgroundBlur { .. } => {
                effects = effects.max(frame_bytes() + backdrop_bytes(dl));
            }
            PaintCmd::Glass { spec, .. } => {
                let n = spec.params.lattice_cells() as u32;
                glass_tile = glass_tile.max(glass_tile_bytes(dl, n));
                if isolated_blurred.iter().any(|&b| b) {
                    effects = effects.max(frame_bytes() + backdrop_bytes(dl));
                }
            }
            PaintCmd::DropShadow { .. }
            | PaintCmd::InnerShadow { .. }
            | PaintCmd::FillBoolean { .. }
            | PaintCmd::StrokeBoolean { .. } => {
                effects = effects.max(mask_bytes());
            }
            _ => {}
        }
    }
    let layers = frame_bytes().saturating_mul(1 + deepest_layer(dl));
    let texels = texels(FrameArea::full(size));
    texels
        .saturating_mul(layers.saturating_add(effects))
        .saturating_add(glass_tile)
        .saturating_add(output_bytes(texels))
}

fn opens_layer(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. }
    )
}

fn closes_layer(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer | PaintCmd::PopMaskGroup
    )
}

fn most_background_blurs(cmd: &PaintCmd) -> usize {
    match cmd {
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => bg_blurs.len(),
        PaintCmd::BackgroundBlur { .. } => 1,
        _ => 0,
    }
}

/// How many [`Step`]s the walk may take for `cmd`, closing its layer included.
fn most_steps(cmd: &PaintCmd) -> usize {
    match cmd {
        PaintCmd::DropShadow { .. }
        | PaintCmd::InnerShadow { .. }
        | PaintCmd::FillBoolean { .. }
        | PaintCmd::StrokeBoolean { .. }
        | PaintCmd::BeginMaskContent => 1,
        // A glass inside a blurred layer emits both its tile cost and a canvas snapshot spill.
        PaintCmd::Glass { .. } => 2,
        _ if opens_layer(cmd) => 2 + most_background_blurs(cmd),
        _ => most_background_blurs(cmd),
    }
}

/// What a layer needs from the frame below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Below {
    Nothing,
    /// It starts with those pixels.
    Pixels,
    /// It lies over background blurs and takes a frame of the same size.
    SameFrame,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Layer {
    /// Its frame if nothing cropped it.
    pub(super) region: FrameArea,
    /// What the clips around it leave of `region`.
    pub(super) visible: FrameArea,
    pub(super) below: Below,
    /// True when the layer uses a progressive 1024-cell-per-tile blur (2x per side, 4x cell count).
    pub(super) is_progressive: bool,
    /// Canvas-texel read reach for a `TEXTURE` (`GRAIN`) layer (`0` for non-texture layers).
    pub(super) texture_read_reach: u32,
}

/// An effect that computes more texels than it shows.
#[derive(Debug, Clone, Copy)]
pub(super) struct Spill {
    /// Beyond this box nothing is computed.
    pub(super) region: FrameArea,
    /// What the clips around it leave of `region`.
    pub(super) visible: FrameArea,
    /// Texels around those it shows from which it computes them.
    pub(super) reach: u32,
    /// Bytes per texel of the frame over `region` that it is drawn into first, if it is one that a layer lies over.
    pub(super) copy: u64,
    /// True when a progressive background blur builds a 1024-cell-per-tile table (2x per side).
    pub(super) is_progressive: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Step {
    /// Both by the index of the layer.
    Open(usize),
    Close(usize),
    MaskContent,
    /// Reads what is drawn already, in all open frames.
    BackgroundBlur(Spill),
    /// Redraws one `2n x 2n` tile at a time where `visible` meets the window.
    Glass {
        visible: FrameArea,
        tile_bytes: u64,
        tile_side: u32,
    },
    /// Reads only textures of its own.
    Shadow(Spill),
    /// A Boolean, which is drawn as a mask of this box.
    Mask(FrameArea),
}

/// A frame that is open at some point of the walk.
struct OpenFrame {
    region: FrameArea,
    /// `None` for the root.
    layer: Option<usize>,
    /// What each open clip leaves of `region`, innermost last.
    scissors: Vec<FrameArea>,
    /// Whether it is under a vector mask, which is a clip of the frame below.
    masked_by_clip: bool,
    /// Whether this frame or an enclosing one applies a layer blur, forcing glass fallback snapshots.
    is_blurred: bool,
    /// Drawn into the frame below when it closes.
    background_blurs: Vec<Spill>,
}

impl OpenFrame {
    fn over(region: FrameArea) -> Self {
        Self {
            region,
            layer: None,
            scissors: Vec::new(),
            masked_by_clip: false,
            is_blurred: false,
            background_blurs: Vec::new(),
        }
    }

    fn visible(&self) -> FrameArea {
        self.scissors.last().copied().unwrap_or(self.region)
    }

    fn spill(&self, region: FrameArea, reach: u32) -> Spill {
        let region = overlap(region, self.region);
        Spill {
            region,
            visible: overlap(region, self.visible()),
            reach,
            copy: 0,
            is_progressive: false,
        }
    }
}

/// All frames of a list on the whole canvas; stays charged until drop.
#[derive(Debug)]
pub(in crate::raster::gpu) struct Frames {
    pub(in crate::raster::gpu) bounds: LayerBounds,
    pub(in crate::raster::gpu) boxes: CommandBoxes,
    pub(super) canvas: FrameArea,
    pub(super) layers: Vec<Layer>,
    /// In the order of their commands; empty for a list whose layers and clips do not nest.
    pub(super) steps: Vec<(usize, Step)>,
    /// Bytes per texel of the canvas behind a background blur.
    pub(super) backdrop: u64,
    _reservation: MemoryReservation,
}

impl Frames {
    pub(in crate::raster::gpu) fn derive(
        dl: &DisplayList,
        canvas: &Canvas,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        Self::derive_for(dl, 0..dl.commands.len(), canvas, budget)
    }

    /// What `commands`, which must be balanced, open on `canvas`.
    pub(in crate::raster::gpu) fn derive_for(
        dl: &DisplayList,
        commands: Range<usize>,
        canvas: &Canvas,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let bounds = LayerBounds::derive(
            dl,
            commands.clone(),
            canvas.viewport_ts,
            (canvas.eff_scale, canvas.kernel),
            canvas.size,
            budget,
        )?;
        let walked = &dl.commands[commands.clone()];
        let layers = walked.iter().filter(|cmd| opens_layer(cmd)).count();
        let steps: usize = walked.iter().map(most_steps).sum();
        let bytes = layers * size_of::<Layer>() + steps * size_of::<(usize, Step)>();
        let reservation = budget.try_reserve(bytes)?;
        let mut found = Self {
            bounds,
            boxes: CommandBoxes::derive(dl, commands.clone(), canvas, budget)?,
            canvas: FrameArea::full(canvas.size),
            layers: Vec::with_capacity(layers),
            steps: Vec::with_capacity(steps),
            backdrop: backdrop_bytes(dl),
            _reservation: reservation,
        };
        let mut open = vec![OpenFrame::over(found.canvas)];
        let nests = commands.zip(walked);
        let nests = nests
            .map(|command| found.step(dl, canvas, &mut open, command))
            .all(|step| step.is_some());
        if !nests || open.len() != 1 {
            // Only a full replay reports what is malformed, so nothing of it may be cropped or skipped.
            found.steps.clear();
            found.layers.clear();
            found.boxes.clear();
        }
        Ok(found)
    }

    /// `None` when a layer or clip closes that is not open.
    fn step(
        &mut self,
        dl: &DisplayList,
        canvas: &Canvas,
        open: &mut Vec<OpenFrame>,
        (command, cmd): (usize, &PaintCmd),
    ) -> Option<()> {
        if closes_layer(cmd) {
            return self.close(open, command);
        }
        let frame = open.last_mut()?;
        let identity = Transform2D::identity();
        let whole = self.canvas;
        let glass = |frame: &OpenFrame, spec: &BgBlurSpec, prog: Option<ProgressiveBlurSpec>| {
            let shape = clip_box(dl, canvas, Some((spec.path, spec.transform)));
            let reach = match prog {
                Some(pspec) => progressive_blur_px(canvas.kernel, pspec, canvas.eff_scale),
                None => canvas.backdrop_reach(spec.radius),
            };
            Spill {
                is_progressive: prog.is_some(),
                ..frame.spill(shape, reach)
            }
        };
        let mut below = Below::Nothing;
        let mut is_progressive_layer = false;
        let mut texture_read_reach = 0_u32;
        let mut opened = match cmd {
            PaintCmd::PushClip {
                path,
                transform,
                inverted,
                ..
            } => {
                let clip = clip_box(dl, canvas, Some((*path, *transform)));
                let clip = if *inverted { whole } else { clip };
                frame.scissors.push(overlap(frame.visible(), clip));
                return Some(());
            }
            PaintCmd::PopClip => return frame.scissors.pop().map(|_| ()),
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius,
                bg_blurs,
                bounds_hint,
                blend_mode,
                ..
            } => {
                // It is drawn from pictures of its own, so its frame holds only what shows.
                let prog_layer = dl.progressive_layer_blur(command);
                is_progressive_layer = prog_layer.is_some();
                let tex_layer = dl.texture_layer(command);
                texture_read_reach =
                    tex_layer.map_or(0, |spec| spec.read_reach_px(canvas.viewport_ts));
                let blur_reach = isolated_layer_blur_px(
                    canvas.kernel,
                    *layer_blur_radius,
                    prog_layer,
                    canvas.eff_scale,
                );
                let tex_out_reach =
                    tex_layer.map_or(0, |spec| spec.output_reach_px(canvas.viewport_ts));
                let reach = blur_reach.saturating_add(tex_out_reach);
                let region = if bg_blurs.is_empty() {
                    let hint = bounds_hint.or_else(|| self.bounds.get(command));
                    let pad = 2 + reach;
                    hint.map_or(whole, |hint| canvas.touched(identity, hint, pad))
                } else {
                    below = Below::SameFrame;
                    whole
                };
                // Any other mode blends with the blurs where they are.
                let copy = if *blend_mode == BlendMode::Normal {
                    frame_bytes()
                } else {
                    0
                };
                let bg_spills = bg_blurs
                    .iter()
                    .enumerate()
                    .map(|(slot, spec)| Spill {
                        copy,
                        ..glass(frame, spec, dl.progressive_bg_blur(command, slot))
                    })
                    .collect();
                OpenFrame {
                    is_blurred: frame.is_blurred || reach > 0,
                    background_blurs: bg_spills,
                    ..OpenFrame::over(region)
                }
            }
            PaintCmd::PushPassThroughLayer {
                roi_scene_bounds, ..
            } => {
                below = Below::Pixels;
                let region = roi_scene_bounds
                    .map_or(whole, |roi| canvas.touched(identity, roi, FADED_LAYER_PAD));
                OpenFrame {
                    is_blurred: frame.is_blurred,
                    ..OpenFrame::over(region)
                }
            }
            PaintCmd::PushMaskGroup { kind, vector_mask } => {
                let masked_by_clip = *kind == MaskKind::Vector;
                if masked_by_clip {
                    let mask = vector_mask.map(|(path, _, transform)| (path, transform));
                    let clip = clip_box(dl, canvas, mask);
                    frame.scissors.push(overlap(frame.visible(), clip));
                }
                let bounds = self.bounds.get(command);
                let region =
                    bounds.map_or(whole, |hint| canvas.touched(identity, hint, MASK_GROUP_PAD));
                OpenFrame {
                    masked_by_clip,
                    is_blurred: frame.is_blurred,
                    ..OpenFrame::over(region)
                }
            }
            _ => {
                match cmd {
                    PaintCmd::BeginMaskContent => self.steps.push((command, Step::MaskContent)),
                    PaintCmd::BackgroundBlur { spec, .. } => {
                        let spill = Step::BackgroundBlur(glass(
                            frame,
                            spec,
                            dl.progressive_bg_blur(command, 0),
                        ));
                        self.steps.push((command, spill));
                    }
                    PaintCmd::Glass { spec, .. } => {
                        let shape = clip_box(dl, canvas, Some((spec.path, spec.transform)));
                        let visible = overlap(overlap(shape, frame.region), frame.visible());
                        let n_cap = spec.params.lattice_cells() as u32;
                        let tile_bytes = glass_tile_bytes(dl, n_cap);
                        self.steps.push((
                            command,
                            Step::Glass {
                                visible,
                                tile_bytes,
                                tile_side: 2 * n_cap,
                            },
                        ));
                        if frame.is_blurred || !canvas.is_axis_aligned() {
                            let reach = canvas.glass_reach(spec);
                            let spill = Spill {
                                region: overlap(grown(shape, reach), frame.region),
                                visible,
                                reach,
                                copy: 0,
                                is_progressive: false,
                            };
                            self.steps.push((command, Step::BackgroundBlur(spill)));
                        }
                    }
                    PaintCmd::FillBoolean { bool_id, .. } => {
                        let area = canvas.boolean_box(dl, *bool_id, 0.0);
                        let area = overlap(area, frame.region);
                        self.steps.push((command, Step::Mask(area)));
                    }
                    PaintCmd::StrokeBoolean {
                        bool_id, weight, ..
                    } => {
                        let area = canvas.boolean_box(dl, *bool_id, *weight);
                        let area = overlap(area, frame.region);
                        self.steps.push((command, Step::Mask(area)));
                    }
                    _ => {
                        if let Some((area, reach)) = canvas.shadow_mask(dl, cmd) {
                            let spill = Step::Shadow(frame.spill(area, reach));
                            self.steps.push((command, spill));
                        }
                    }
                }
                return Some(());
            }
        };
        opened.region = overlap(opened.region, frame.region);
        opened.layer = Some(self.layers.len());
        let visible = overlap(opened.region, frame.visible());
        self.steps.push((command, Step::Open(self.layers.len())));
        self.layers.push(Layer {
            region: opened.region,
            visible,
            below,
            is_progressive: is_progressive_layer,
            texture_read_reach,
        });
        open.push(opened);
        Some(())
    }

    fn close(&mut self, open: &mut Vec<OpenFrame>, command: usize) -> Option<()> {
        let closed = open.pop()?;
        let below = open.last_mut()?;
        self.steps.push((command, Step::Close(closed.layer?)));
        let blurs = closed.background_blurs.into_iter();
        self.steps
            .extend(blurs.map(|spill| (command, Step::BackgroundBlur(spill))));
        if closed.masked_by_clip {
            below.scissors.pop()?;
        }
        closed.scissors.is_empty().then_some(())
    }
}
