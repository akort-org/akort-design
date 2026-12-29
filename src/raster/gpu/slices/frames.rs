//! One forward walk over a display list: its layers, and the effects that read or compute texels beside those they show, as boxes on the whole canvas.

use std::ops::Range;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(test)]
pub(in crate::raster::gpu) static GLASS_PLAN_SCAN_VISITS: AtomicUsize = AtomicUsize::new(0);

use super::super::device::PoolTextureFormat;
use super::super::pipelines::MSAA_SAMPLES;
use super::super::replay_effects::MASK_GROUP_PAD;
use super::super::replay_state::FrameArea;
use super::boxes::CommandBoxes;
use super::canvas::{Canvas, clip_box, grown, overlap, texels};
use crate::error::DesignResult;
use crate::ir::{BlendMode, MaskKind, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, PaintCmd, PathFillRule, PathId, PathVerb, ProgressiveBlurSpec,
};
use crate::raster::effects::{
    FADED_LAYER_PAD, SharpDrawnBounds, isolated_layer_blur_px, progressive_blur_px,
    sharp_command_read_pad_px, sharp_drawn_bounds,
};
use crate::raster::exact::glass::GlassLattice;
use crate::raster::exact::progressive_blur::progressive_bg_border_pad_canvas_px;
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

/// Bytes per texel of chunked high-winding scratch (`R16Float` + two `Rg16Float` MSAA 4x buffers).
fn chunked_winding_bytes() -> u64 {
    let single = PoolTextureFormat::R16Float.bytes_per_sample();
    let carry = PoolTextureFormat::Rg16Float.bytes_per_sample();
    (single + 2 * carry) * u64::from(MSAA_SAMPLES)
}

/// Extra bytes per texel when a chunked high-winding draw (`72` B/texel) exceeds `frame_bytes()` (`48` B/texel).
fn chunked_winding_extra_bytes() -> u64 {
    drawn_bytes()
        .saturating_add(chunked_winding_bytes())
        .saturating_sub(frame_bytes())
}

/// Whether `path` under `fill_rule` can reach `STENCIL8_WINDING_LIMIT` (`128`) and enter the chunked winding route.
fn may_chunk_winding(dl: &DisplayList, path: PathId, fill_rule: PathFillRule) -> bool {
    if fill_rule != PathFillRule::NonZero {
        return false;
    }
    let Some(data) = dl.path(path) else {
        return false;
    };
    let mut turns = 0_usize;
    for verb in &data.verbs {
        turns += match verb {
            PathVerb::LineTo => 1,
            PathVerb::QuadTo => 2,
            PathVerb::CubicTo => 3,
            PathVerb::MoveTo | PathVerb::Close => 0,
        };
        if turns >= 128 {
            return true;
        }
    }
    false
}

/// Bytes per canvas texel for the two 4x-density (1024-cell/tile) ping-pong textures of a progressive blur.
pub(super) fn progressive_cells_bytes() -> u64 {
    let samples = PoolTextureFormat::Rgba8Unorm.bytes_per_sample() * u64::from(MSAA_SAMPLES);
    8 * samples
}

/// Layer depth and mask presence of a display list and its underlay, computed once in O(N).
#[derive(Debug, Clone, Copy)]
struct BackdropSummary {
    dl_depth: u64,
    underlay_depth: u64,
    has_masks: bool,
}

impl BackdropSummary {
    fn of(dl: &DisplayList) -> Self {
        let (dl_depth, dl_masks) = scan_list(dl);
        let (underlay_depth, ul_masks) = dl.underlay.as_deref().map_or((0, false), scan_list);
        Self {
            dl_depth,
            underlay_depth,
            has_masks: dl_masks || ul_masks,
        }
    }

    /// Bytes per texel of what a background blur opens for the canvas behind it, or the frames of the page behind an export if those take more.
    fn backdrop_bytes(self, dl: &DisplayList) -> u64 {
        let samples = PoolTextureFormat::Rgba8Unorm.bytes_per_sample() * u64::from(MSAA_SAMPLES);
        let page = if dl.underlay.is_some() {
            (1 + self.underlay_depth) * frame_bytes()
        } else {
            0
        };
        let cells = if !dl.has_progressive_bg_blurs() {
            3 * samples
        } else {
            samples + progressive_cells_bytes()
        };
        page.max(cells)
    }

    /// Peak VRAM of one redrawn glass tile (`<= 2n x 2n` picture + `n x 2n` half + `n x n` blurred, plus outline mask / chunked winding when needed).
    fn glass_tile_bytes(self, n_cap: u32, with_outline_mask: bool, chunked_mask: bool) -> u64 {
        let samples = PoolTextureFormat::Rgba8Unorm.bytes_per_sample() * u64::from(MSAA_SAMPLES);
        let n = u64::from(n_cap);
        let side = 2 * n;
        let backdrop_depth = self.dl_depth.max(self.underlay_depth);
        let masks = if self.has_masks { mask_bytes() } else { 0 };
        let picture = (side * side).saturating_mul(
            frame_bytes()
                .saturating_mul(1 + backdrop_depth)
                .saturating_add(masks),
        );
        let blur = (n * side + n * n).saturating_mul(samples);
        let outline_mask = if with_outline_mask {
            (n * n).saturating_mul(samples)
        } else {
            0
        };
        let backdrop_peak = picture.saturating_add(blur).saturating_add(outline_mask);
        if with_outline_mask && chunked_mask {
            // Nonzero high-winding mask takes 72 B/texel (`drawn_bytes + chunked_winding_bytes`) on `2n x 2n` alongside `half`.
            let mask_pic = (side * side).saturating_mul(drawn_bytes() + chunked_winding_bytes());
            let mask_half = (n * side).saturating_mul(samples);
            backdrop_peak.max(mask_pic.saturating_add(mask_half))
        } else {
            backdrop_peak
        }
    }
}

/// Computes deepest layer nesting and mask presence in a single linear pass over `dl`.
fn scan_list(dl: &DisplayList) -> (u64, bool) {
    #[cfg(test)]
    GLASS_PLAN_SCAN_VISITS.fetch_add(dl.commands.len(), Ordering::Relaxed);
    let (mut open, mut deepest, mut has_masks) = (0_u64, 0_u64, false);
    for cmd in &dl.commands {
        if opens_layer(cmd) {
            open += 1;
            deepest = deepest.max(open);
        } else if closes_layer(cmd) {
            open = open.saturating_sub(1);
        } else if matches!(
            cmd,
            PaintCmd::DropShadow { .. }
                | PaintCmd::InnerShadow { .. }
                | PaintCmd::FillBoolean { .. }
                | PaintCmd::StrokeBoolean { .. }
        ) {
            has_masks = true;
        }
    }
    (deepest, has_masks)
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

/// An upper bound of what the whole canvas needs that takes nothing but the nesting of the layers.
pub(in crate::raster::gpu) fn whole_frame_bound(dl: &DisplayList, size: [u32; 2]) -> u64 {
    let summary = BackdropSummary::of(dl);
    let backdrop = summary.backdrop_bytes(dl);
    let mut effects = 0_u64;
    let mut glass_tile = 0_u64;
    let mut isolated_flags: Vec<(bool, bool)> = Vec::new();
    let mut blurred_depth = 0_usize;
    let mut open_layers = 0_u64;
    let mut open_textured = 0_u64;
    let mut peak_stack = frame_bytes();
    for (at, cmd) in dl.commands.iter().enumerate() {
        if opens_layer(cmd) {
            open_layers += 1;
        } else if closes_layer(cmd) {
            open_layers = open_layers.saturating_sub(1);
        }
        match cmd {
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius,
                bg_blurs,
                ..
            } => {
                let is_blurred = layer_blur_radius.is_some_and(|r| r.is_finite() && r > 0.0)
                    || dl.progressive_layer_blur(at).is_some();
                let is_textured = dl.texture_layer(at).is_some();
                isolated_flags.push((is_blurred, is_textured));
                blurred_depth += usize::from(is_blurred);
                open_textured += u64::from(is_textured);
                if !bg_blurs.is_empty() {
                    effects = effects.max(frame_bytes() + backdrop);
                }
                if dl.progressive_layer_blur(at).is_some() {
                    effects = effects.max(progressive_cells_bytes());
                }
            }
            PaintCmd::PopIsolatedLayer => {
                if let Some((was_blurred, was_textured)) = isolated_flags.pop() {
                    blurred_depth = blurred_depth.saturating_sub(usize::from(was_blurred));
                    open_textured = open_textured.saturating_sub(u64::from(was_textured));
                }
            }
            PaintCmd::BackgroundBlur { .. } => {
                effects = effects.max(frame_bytes() + backdrop);
            }
            PaintCmd::Glass { spec, .. } => {
                // Rounded `GlassLattice::n_cells` can reach `n_cap + 2` depending on scale.
                let n = spec.params.lattice_cells() as u32 + 2;
                let with_mask = !spec.is_rounded_box && spec.params.effective_depth() > 1.0e-9;
                let chunked = may_chunk_winding(dl, spec.path, spec.fill_rule);
                glass_tile = glass_tile.max(summary.glass_tile_bytes(n, with_mask, chunked));
                if chunked {
                    effects = effects.max(chunked_winding_extra_bytes());
                }
                if blurred_depth > 0 {
                    effects = effects.max(frame_bytes() + backdrop);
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
        // Stacked texture layers keep each enclosing source frame open while replaying inner levels.
        let current_stack = frame_bytes()
            .saturating_mul(1 + open_layers)
            .saturating_add(open_textured.saturating_mul(frame_bytes() + pixel_bytes()));
        peak_stack = peak_stack.max(current_stack);
    }
    let texels = texels(FrameArea::full(size));
    texels
        .saturating_mul(peak_stack.saturating_add(effects))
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
    /// Extra canvas-texel border needed by children of a sharp progressive surface.
    pub(super) sharp_read_pad: [u32; 2],
    /// Drawn canvas-texel bounds of a progressive layer's commands.
    pub(super) sharp_drawn: SharpDrawnBounds,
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
    /// Command index that opened this layer.
    open_cmd: usize,
    /// What each open clip leaves of `region`, innermost last.
    scissors: Vec<FrameArea>,
    /// Whether it is under a vector mask, which is a clip of the frame below.
    masked_by_clip: bool,
    /// Whether this frame or an enclosing one applies a layer blur, forcing glass fallback snapshots.
    is_blurred: bool,
    /// Drawn into the frame below when it closes.
    background_blurs: Vec<Spill>,
    /// Accumulated child read padding for a sharp progressive surface.
    sharp_read_pad: [u32; 2],
}

impl OpenFrame {
    fn over(region: FrameArea) -> Self {
        Self {
            region,
            layer: None,
            open_cmd: 0,
            scissors: Vec::new(),
            masked_by_clip: false,
            is_blurred: false,
            background_blurs: Vec::new(),
            sharp_read_pad: [0, 0],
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

    /// Bounds-only view with empty steps/boxes for frames extending outside `[0..canvas.size]`.
    pub(in crate::raster::gpu) fn derive_bounds_only(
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
        Ok(Self {
            bounds,
            boxes: CommandBoxes::empty(commands.start, budget)?,
            canvas: FrameArea::full(canvas.size),
            layers: Vec::new(),
            steps: Vec::new(),
            backdrop: 0,
            _reservation: budget.try_reserve(0)?,
        })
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
        let summary = BackdropSummary::of(dl);
        let mut found = Self {
            bounds,
            boxes: CommandBoxes::derive(dl, commands.clone(), canvas, budget)?,
            canvas: FrameArea::full(canvas.size),
            layers: Vec::with_capacity(layers),
            steps: Vec::with_capacity(steps),
            backdrop: summary.backdrop_bytes(dl),
            _reservation: reservation,
        };
        let mut open = vec![OpenFrame::over(found.canvas)];
        let mut nests = true;
        for command in commands.zip(walked) {
            if found
                .step(dl, canvas, summary, budget, &mut open, command)?
                .is_none()
            {
                nests = false;
                break;
            }
        }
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
        summary: BackdropSummary,
        budget: &RequestMemoryBudget,
        open: &mut Vec<OpenFrame>,
        (command, cmd): (usize, &PaintCmd),
    ) -> DesignResult<Option<()>> {
        if closes_layer(cmd) {
            return self.close(dl, canvas, budget, open, command);
        }
        let Some(frame) = open.last_mut() else {
            return Ok(None);
        };
        let [pad_x, pad_y] = sharp_command_read_pad_px(
            dl,
            command,
            canvas.viewport_ts,
            canvas.eff_scale,
            canvas.kernel,
        );
        frame.sharp_read_pad[0] = frame.sharp_read_pad[0].saturating_add(pad_x);
        frame.sharp_read_pad[1] = frame.sharp_read_pad[1].saturating_add(pad_y);
        let identity = Transform2D::identity();
        let whole = self.canvas;
        let glass = |frame: &OpenFrame, spec: &BgBlurSpec, prog: Option<ProgressiveBlurSpec>| {
            let shape = clip_box(dl, canvas, Some((spec.path, spec.transform)));
            match prog {
                Some(pspec) => {
                    let rc_max = f64::from(canvas.kernel.reach(pspec.max_radius()))
                        * f64::from(canvas.eff_scale);
                    let border = progressive_bg_border_pad_canvas_px(rc_max, pspec.s_theta())
                        .ceil()
                        .clamp(0.0, f64::from(1 << 24)) as u32;
                    let reach =
                        progressive_blur_px(canvas.kernel, pspec, canvas.eff_scale).max(border);
                    let region = overlap(grown(shape, border), frame.region);
                    let visible = overlap(overlap(shape, frame.region), frame.visible());
                    Spill {
                        region,
                        visible,
                        reach,
                        copy: 0,
                        is_progressive: true,
                    }
                }
                None => frame.spill(shape, canvas.backdrop_reach(spec.radius, spec.transform)),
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
                return Ok(Some(()));
            }
            PaintCmd::PopClip => return Ok(frame.scissors.pop().map(|_| ())),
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
                let copy = if matches!(*blend_mode, BlendMode::Normal | BlendMode::PassThrough) {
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
                        let n_cells = GlassLattice::new(spec.params, f64::from(canvas.eff_scale))
                            .n_cells as u32;
                        let with_mask =
                            !spec.is_rounded_box && spec.params.effective_depth() > 1.0e-9;
                        let mask_n = if with_mask {
                            let fwd = crate::raster::exact::glass::GlassTransform::from_canvas_ts(
                                canvas.viewport_ts,
                                spec.transform,
                            )
                            .map_or([canvas.eff_scale, 0.0, 0.0, canvas.eff_scale], |xf| {
                                xf.fwd_linear
                            });
                            GlassLattice::new_outline_mask(
                                spec.params,
                                f64::from(canvas.eff_scale),
                                fwd,
                            )
                            .n_cells as u32
                        } else {
                            0
                        };
                        let n_peak = n_cells.max(mask_n);
                        let chunked = may_chunk_winding(dl, spec.path, spec.fill_rule);
                        let mut tile_bytes = summary.glass_tile_bytes(n_peak, with_mask, chunked);
                        if chunked {
                            let samples = PoolTextureFormat::Rgba8Unorm.bytes_per_sample()
                                * u64::from(MSAA_SAMPLES);
                            let held_tiles = (1 + u64::from(with_mask))
                                * u64::from(n_peak)
                                * u64::from(n_peak)
                                * samples;
                            let main_extra =
                                texels(frame.region).saturating_mul(chunked_winding_extra_bytes());
                            tile_bytes = tile_bytes.max(main_extra.saturating_add(held_tiles));
                        }
                        self.steps.push((
                            command,
                            Step::Glass {
                                visible,
                                tile_bytes,
                                tile_side: 2 * n_peak,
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
                return Ok(Some(()));
            }
        };
        opened.region = overlap(opened.region, frame.region);
        opened.layer = Some(self.layers.len());
        opened.open_cmd = command;
        let visible = overlap(opened.region, frame.visible());
        self.steps.push((command, Step::Open(self.layers.len())));
        self.layers.push(Layer {
            region: opened.region,
            visible,
            below,
            is_progressive: is_progressive_layer,
            sharp_read_pad: [0, 0],
            sharp_drawn: SharpDrawnBounds::Unknown,
            texture_read_reach,
        });
        open.push(opened);
        Ok(Some(()))
    }

    fn close(
        &mut self,
        dl: &DisplayList,
        canvas: &Canvas,
        budget: &RequestMemoryBudget,
        open: &mut Vec<OpenFrame>,
        command: usize,
    ) -> DesignResult<Option<()>> {
        let Some(closed) = open.pop() else {
            return Ok(None);
        };
        let Some(below) = open.last_mut() else {
            return Ok(None);
        };
        let Some(layer_idx) = closed.layer else {
            return Ok(None);
        };
        self.layers[layer_idx].sharp_read_pad = closed.sharp_read_pad;
        if self.layers[layer_idx].is_progressive {
            self.layers[layer_idx].sharp_drawn = sharp_drawn_bounds(
                dl,
                closed.open_cmd + 1..command,
                canvas.viewport_ts,
                (canvas.eff_scale, canvas.kernel),
                budget,
            )?;
        }
        below.sharp_read_pad[0] = below.sharp_read_pad[0].saturating_add(closed.sharp_read_pad[0]);
        below.sharp_read_pad[1] = below.sharp_read_pad[1].saturating_add(closed.sharp_read_pad[1]);
        self.steps.push((command, Step::Close(layer_idx)));
        let blurs = closed.background_blurs.into_iter();
        self.steps
            .extend(blurs.map(|spill| (command, Step::BackgroundBlur(spill))));
        if closed.masked_by_clip && below.scissors.pop().is_none() {
            return Ok(None);
        }
        Ok(closed.scissors.is_empty().then_some(()))
    }
}
