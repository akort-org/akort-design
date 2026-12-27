//! The bounds of the layers of a list, for frames that hold no more than they need.

use std::ops::Range;

use super::{Extent, REGION_PAD_PX, Scene};
use crate::error::DesignResult;
use crate::ir::{BlurKernel, MaskKind, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::effects::isolated_layer_blur_px;

impl Extent {
    fn hint(self) -> Option<[f32; 4]> {
        match self {
            // A transparent layer changes nothing wherever it lies, so any single point will do.
            Self::Empty => Some([0.0; 4]),
            Self::Known(bounds) => Some(bounds.map(|v| v as f32)),
            Self::Unknown => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayerKind {
    Isolated,
    PassThrough,
    /// Still waiting for its `BeginMaskContent`.
    MaskSource,
    MaskContent,
}

#[derive(Debug)]
struct OpenLayer {
    kind: LayerKind,
    /// Table entry that receives what is known when the layer closes.
    entry: usize,
    /// What the layer's own frame shows or reads.
    inside: Extent,
    /// What closing the layer touches in its parent besides the layer itself.
    outside: Extent,
    /// Scene units by which a layer blur spreads and reads around the layer.
    blur: f64,
    clips: usize,
}

impl OpenLayer {
    fn new(kind: LayerKind, entry: usize) -> Self {
        Self {
            kind,
            entry,
            inside: Extent::Empty,
            outside: Extent::Empty,
            blur: 0.0,
            clips: 0,
        }
    }
}

/// Adds the table entry of the layer that `command` opens; an entry without bounds needs the whole frame.
fn open_layer(entries: &mut Vec<Entry>, command: usize, kind: LayerKind) -> OpenLayer {
    entries.push(Entry {
        command,
        bounds: None,
    });
    OpenLayer::new(kind, entries.len() - 1)
}

fn close(stack: &mut Vec<OpenLayer>, kind: LayerKind) -> Option<OpenLayer> {
    stack.pop_if(|layer| layer.kind == kind && layer.clips == 0)
}

#[derive(Debug)]
struct Entry {
    command: usize,
    bounds: Option<[f32; 4]>,
}

/// Derived bounds by the index of the push command they belong to; stays charged until drop.
#[derive(Debug)]
pub(in crate::raster) struct LayerBounds {
    /// Sorted by command.
    entries: Vec<Entry>,
    _reservation: MemoryReservation,
}

impl LayerBounds {
    /// For the layers that `commands` open; takes the values of one replay attempt; offsets of effects are in its target pixels.
    pub(in crate::raster) fn derive(
        dl: &DisplayList,
        commands: Range<usize>,
        viewport_ts: Transform2D,
        blur_scale: (f32, BlurKernel),
        target_size: [u32; 2],
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let (layers, depth) = measure(&dl.commands[commands.clone()]);
        let scene = Scene::new(dl, viewport_ts, blur_scale, target_size).filter(|_| layers > 0);
        let Some(mut scene) = scene else {
            return Ok(Self {
                entries: Vec::new(),
                _reservation: budget.try_reserve(0)?,
            });
        };
        let table_bytes = layers.saturating_mul(size_of::<Entry>());
        let stack_bytes = depth.saturating_mul(size_of::<OpenLayer>());
        let mut reservation = budget.try_reserve(table_bytes.saturating_add(stack_bytes))?;
        let (mut entries, mut stack) = (Vec::with_capacity(layers), Vec::with_capacity(depth));
        if scene.walk(commands, &mut entries, &mut stack).is_none() {
            // Only a full replay reports what is malformed, so none of its layers may be skipped or cropped.
            entries.clear();
        }
        drop(stack);
        reservation.resize(table_bytes)?;
        Ok(Self {
            entries,
            _reservation: reservation,
        })
    }

    /// `None` when the layer needs the whole frame or already has a hint.
    pub(in crate::raster) fn get(&self, command: usize) -> Option<[f32; 4]> {
        let found = self
            .entries
            .binary_search_by_key(&command, |entry| entry.command);
        self.entries.get(found.ok()?)?.bounds
    }
}

/// Scene-space extent where commands in `commands` can draw any non-transparent pixel (`Unknown` if unknown or unbalanced).
pub(in crate::raster) fn drawn_extent(
    dl: &DisplayList,
    commands: Range<usize>,
    viewport_ts: Transform2D,
    blur_scale: (f32, BlurKernel),
    target_size: [u32; 2],
    budget: &RequestMemoryBudget,
) -> DesignResult<Extent> {
    let Some(mut scene) = Scene::new(dl, viewport_ts, blur_scale, target_size) else {
        return Ok(Extent::Unknown);
    };
    let (_, depth) = measure(&dl.commands[commands.clone()]);
    let stack_bytes = depth
        .saturating_add(1)
        .saturating_mul(size_of::<OpenLayer>());
    let _reservation = budget.try_reserve(stack_bytes)?;
    let mut stack = Vec::with_capacity(depth + 1);
    stack.push(OpenLayer::new(LayerKind::Isolated, 0));
    Ok(scene
        .walk_drawn(commands, &mut stack)
        .unwrap_or(Extent::Unknown))
}

/// Layers over background blurs always take the whole frame, whatever their bounds.
fn needs_bounds(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PushIsolatedLayer { bg_blurs, bounds_hint: None, .. } if bg_blurs.is_empty()
    )
}

/// Number of layers of any kind and their deepest nesting.
fn measure(commands: &[PaintCmd]) -> (usize, usize) {
    let (mut layers, mut open, mut deepest) = (0_usize, 0_usize, 0_usize);
    for cmd in commands {
        match cmd {
            PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. } => {
                layers += 1;
                open += 1;
                deepest = deepest.max(open);
            }
            PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer | PaintCmd::PopMaskGroup => {
                open = open.saturating_sub(1);
            }
            _ => {}
        }
    }
    (layers, deepest)
}

impl Scene<'_> {
    /// Fills `entries` in command order; `None` when layers and clips do not nest.
    fn walk(
        &mut self,
        commands: Range<usize>,
        entries: &mut Vec<Entry>,
        stack: &mut Vec<OpenLayer>,
    ) -> Option<()> {
        let dl = self.dl;
        for (command, cmd) in commands.clone().zip(&dl.commands[commands]) {
            let touched = match cmd {
                // The GPU replay never culls by `cull_bounds`.
                PaintCmd::BeginSubtree { .. } | PaintCmd::EndSubtree => continue,
                // Clips only remove ink, but a missing path must still be reported.
                PaintCmd::PushClip { path, .. } => {
                    if let Some(layer) = stack.last_mut() {
                        layer.clips += 1;
                    }
                    self.known_path(*path)
                }
                PaintCmd::PopClip => {
                    if let Some(layer) = stack.last_mut() {
                        layer.clips = layer.clips.checked_sub(1)?;
                    }
                    continue;
                }
                PaintCmd::PushIsolatedLayer {
                    layer_blur_radius,
                    bg_blurs,
                    ..
                } => {
                    let mut layer = open_layer(entries, command, LayerKind::Isolated);
                    let blur_reach = isolated_layer_blur_px(
                        self.kernel,
                        *layer_blur_radius,
                        dl.progressive_layer_blur(command),
                        self.eff_scale,
                    );
                    let tex_reach = dl
                        .texture_layer(command)
                        .map_or(0, |tex| tex.output_reach_px(self.viewport));
                    layer.blur =
                        self.px(f64::from(blur_reach.saturating_add(tex_reach)) + REGION_PAD_PX);
                    for (slot, spec) in bg_blurs.iter().enumerate() {
                        let prog = dl.progressive_bg_blur(command, slot);
                        layer.outside = layer.outside.union(self.background_blur(spec, prog));
                    }
                    stack.push(layer);
                    continue;
                }
                PaintCmd::PopIsolatedLayer => {
                    let layer = close(stack, LayerKind::Isolated)?;
                    let entry = entries.get_mut(layer.entry)?;
                    if needs_bounds(dl.commands.get(entry.command)?) {
                        entry.bounds = layer.inside.hint();
                    }
                    layer.inside.grown(layer.blur).union(layer.outside)
                }
                // The region only cuts the content; outside of the content the layer equals its snapshot.
                PaintCmd::PushPassThroughLayer { .. } => {
                    let mut layer = open_layer(entries, command, LayerKind::PassThrough);
                    layer.blur = self.px(REGION_PAD_PX);
                    stack.push(layer);
                    continue;
                }
                PaintCmd::PopPassThroughLayer => {
                    let layer = close(stack, LayerKind::PassThrough)?;
                    layer.inside.grown(layer.blur)
                }
                // Sources count like content, because cropping their effects would change the mask.
                PaintCmd::PushMaskGroup { kind, vector_mask } => {
                    let mut layer = open_layer(entries, command, LayerKind::MaskSource);
                    if let Some((path, ..)) = vector_mask {
                        layer.inside = match kind {
                            MaskKind::Vector => self.known_path(*path),
                            MaskKind::Alpha | MaskKind::Luminance => Extent::Unknown,
                        };
                    }
                    stack.push(layer);
                    continue;
                }
                PaintCmd::BeginMaskContent => {
                    let mut layer = close(stack, LayerKind::MaskSource)?;
                    layer.kind = LayerKind::MaskContent;
                    stack.push(layer);
                    continue;
                }
                PaintCmd::PopMaskGroup => {
                    let layer = close(stack, LayerKind::MaskContent)?;
                    entries.get_mut(layer.entry)?.bounds = layer.inside.hint();
                    layer.inside
                }
                drawn => self.touched_at(command, drawn),
            };
            if let Some(layer) = stack.last_mut() {
                layer.inside = layer.inside.union(touched);
            }
        }
        stack.is_empty().then_some(())
    }

    /// Walks `commands` accumulating only where pixels can be drawn; `None` when layers/clips are unbalanced.
    fn walk_drawn(&mut self, commands: Range<usize>, stack: &mut Vec<OpenLayer>) -> Option<Extent> {
        let dl = self.dl;
        for (command, cmd) in commands.clone().zip(&dl.commands[commands]) {
            let drawn = match cmd {
                PaintCmd::BeginSubtree { .. } | PaintCmd::EndSubtree => continue,
                PaintCmd::PushClip { path, .. } => {
                    stack.last_mut()?.clips += 1;
                    self.known_path(*path)
                }
                PaintCmd::PopClip => {
                    let layer = stack.last_mut()?;
                    layer.clips = layer.clips.checked_sub(1)?;
                    continue;
                }
                PaintCmd::PushIsolatedLayer {
                    layer_blur_radius,
                    bg_blurs,
                    ..
                } => {
                    let mut layer = OpenLayer::new(LayerKind::Isolated, 0);
                    let blur_reach = isolated_layer_blur_px(
                        self.kernel,
                        *layer_blur_radius,
                        dl.progressive_layer_blur(command),
                        self.eff_scale,
                    );
                    let tex_reach = dl
                        .texture_layer(command)
                        .map_or(0, |tex| tex.output_reach_px(self.viewport));
                    layer.blur =
                        self.px(f64::from(blur_reach.saturating_add(tex_reach)) + REGION_PAD_PX);
                    for spec in bg_blurs {
                        let shape = self
                            .path(spec.path, &spec.transform)
                            .grown(self.px(REGION_PAD_PX));
                        layer.outside = layer.outside.union(shape);
                    }
                    stack.push(layer);
                    continue;
                }
                PaintCmd::PopIsolatedLayer => {
                    if stack.len() <= 1 {
                        return None;
                    }
                    let layer = close(stack, LayerKind::Isolated)?;
                    layer.inside.grown(layer.blur).union(layer.outside)
                }
                PaintCmd::PushPassThroughLayer { .. } => {
                    let mut layer = OpenLayer::new(LayerKind::PassThrough, 0);
                    layer.blur = self.px(REGION_PAD_PX);
                    stack.push(layer);
                    continue;
                }
                PaintCmd::PopPassThroughLayer => {
                    let layer = close(stack, LayerKind::PassThrough)?;
                    layer.inside.grown(layer.blur)
                }
                PaintCmd::PushMaskGroup { kind, vector_mask } => {
                    let mut layer = OpenLayer::new(LayerKind::MaskSource, 0);
                    if let Some((path, ..)) = vector_mask {
                        layer.inside = match kind {
                            MaskKind::Vector => self.known_path(*path),
                            MaskKind::Alpha | MaskKind::Luminance => Extent::Unknown,
                        };
                    }
                    stack.push(layer);
                    continue;
                }
                PaintCmd::BeginMaskContent => {
                    let mut layer = close(stack, LayerKind::MaskSource)?;
                    layer.kind = LayerKind::MaskContent;
                    stack.push(layer);
                    continue;
                }
                PaintCmd::PopMaskGroup => close(stack, LayerKind::MaskContent)?.inside,
                cmd => self.drawn(cmd),
            };
            let top = stack.last_mut()?;
            top.inside = top.inside.union(drawn);
        }
        (stack.len() == 1 && stack[0].clips == 0).then(|| stack[0].inside)
    }
}
