//! How far layer frames may be cropped without changing a visible pixel: to the scene bounds of everything an isolated layer without a `bounds_hint` touches, and to the visible pixels plus the reach of the effects inside any layer.

use std::f64::consts::SQRT_2;

use super::EXACT_BLUR_SIGMA;
use super::replay_effects::blur_reach;
use crate::error::DesignResult;
use crate::ir::{MaskKind, StrokeAlign, StrokeCap, StrokeJoin, Transform2D};
use crate::limits::{MAX_AST_DEPTH, MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayList, EffectSource, PaintCmd, PathData, PathId,
    PathVerb, StrokeSpec,
};
use crate::raster::effects::{clamp_effect_sigma, scaled_effect_i64, tent_reach_px};
use crate::raster::halo::BACKDROP_FILL_RADIUS;

/// Eight f32 rounding errors, relative to the largest term of a mapped coordinate.
const F32_SLACK: f64 = 1.0 / 2_097_152.0;
/// Reach of an arrow cap in weights of at least 1: its wings lie sqrt(3^2 + 1.5^2) from the tip and may be stroked half a weight wide.
const ARROW_REACH: f64 = 4.0;
/// Pixels around a stroke for the stroker's tolerance and for hairlines, which are one pixel wide at any scale.
const STROKE_PAD_PX: f64 = 2.0;
/// Pixels that every isolated layer and blur region keeps around its content besides the blur reach.
const REGION_PAD_PX: f64 = 2.0;
/// Pixels by which the box and linear filters of the deepest blur pyramid read beyond its kernel.
const PYRAMID_SLACK_PX: u32 = 64;

/// Scene-space box of everything some commands touch.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Extent {
    /// Nothing is touched at all.
    Empty,
    /// Finite `[min_x, min_y, max_x, max_y]`.
    Known([f64; 4]),
    /// Contagious: a union with it is unknown too.
    Unknown,
}

fn join(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// Directly constructed paths that start without `MoveTo` draw from the implicit `(0, 0)` origin,
/// which is not present in `path.points` / `path.bounds`.
fn path_local_bounds(path: &PathData) -> [f64; 4] {
    let mut bounds = path.bounds.map(f64::from);
    if !matches!(path.verbs.first(), Some(PathVerb::MoveTo)) {
        bounds = join(bounds, [0.0; 4]);
    }
    bounds
}

impl Extent {
    fn known(bounds: [f64; 4]) -> Self {
        if bounds.iter().all(|v| v.is_finite()) {
            Self::Known(bounds)
        } else {
            Self::Unknown
        }
    }

    /// Box of a node-local rectangle in the scene, widened by what the replay's f32 math may be off.
    fn mapped(ts: &Transform2D, local: [f64; 4]) -> Self {
        if !local.iter().all(|v| v.is_finite()) {
            return Self::Unknown;
        }
        let [x0, y0, x1, y1] = local;
        let axis = |along_x: f32, along_y: f32, shift: f32| {
            let [along_x, along_y, shift] = [along_x, along_y, shift].map(f64::from);
            let ([a, b], [c, d]) = ([along_x * x0, along_x * x1], [along_y * y0, along_y * y1]);
            let largest = a.abs().max(b.abs()) + c.abs().max(d.abs()) + shift.abs();
            let slack = largest * F32_SLACK;
            let low = a.min(b) + c.min(d) + shift - slack;
            [low, a.max(b) + c.max(d) + shift + slack]
        };
        let [left, right] = axis(ts.m00, ts.m01, ts.m02);
        let [top, bottom] = axis(ts.m10, ts.m11, ts.m12);
        Self::known([left, top, right, bottom])
    }

    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Empty, extent) | (extent, Self::Empty) => extent,
            (Self::Known(a), Self::Known(b)) => Self::Known(join(a, b)),
        }
    }

    fn grown(self, by: f64) -> Self {
        match self {
            Self::Known([x0, y0, x1, y1]) => Self::known([x0 - by, y0 - by, x1 + by, y1 + by]),
            Self::Empty | Self::Unknown => self,
        }
    }

    fn shifted(self, [x, y]: [f64; 2]) -> Self {
        match self {
            Self::Known([x0, y0, x1, y1]) => Self::known([x0 + x, y0 + y, x1 + x, y1 + y]),
            Self::Empty | Self::Unknown => self,
        }
    }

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
    /// Pixels from its frame's edges within which cropping that frame may have changed the content so far.
    reach: u32,
    /// Pixels by which closing the layer adds to `reach`.
    blur_reach: u32,
    /// Pixels by which the background blurs under the layer add to the parent's `reach`.
    backdrop_reach: u32,
    /// Whether the content reads what the frames below show, so that its reach adds to theirs.
    sees_below: bool,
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
            reach: 0,
            blur_reach: 0,
            backdrop_reach: 0,
            // Such a layer starts as the pixels of its parent.
            sees_below: kind == LayerKind::PassThrough,
            clips: 0,
        }
    }
}

/// Hands the reach of a closed layer on to its parent.
fn hand_on_reach(stack: &mut [OpenLayer], layer: &OpenLayer, entry_reach: u32) {
    if let Some(parent) = stack.last_mut() {
        let read_from = if layer.sees_below { parent.reach } else { 0 };
        let behind = parent.reach.saturating_add(layer.backdrop_reach);
        parent.reach = behind.max(read_from.saturating_add(entry_reach));
        parent.sees_below |= layer.sees_below || layer.backdrop_reach > 0;
    }
}

/// Adds the table entry of the layer that `command` opens; an entry without bounds needs the whole frame.
fn open_layer(entries: &mut Vec<Entry>, command: usize, kind: LayerKind) -> OpenLayer {
    entries.push(Entry {
        command,
        bounds: None,
        reach: 0,
    });
    OpenLayer::new(kind, entries.len() - 1)
}

/// Pixels of a scene length in either direction, rounded up twice for effects that round it themselves.
fn scaled_effect_px(value: f32, eff_scale: f32, max_side: i64) -> u32 {
    let pixels = (f64::from(value) * f64::from(eff_scale)).abs().ceil() + 1.0;
    // Nothing reaches farther than the target is large; a value that is not finite counts as that far.
    let max = max_side as f64;
    if pixels <= max {
        pixels as u32
    } else {
        max as u32
    }
}

fn close(stack: &mut Vec<OpenLayer>, kind: LayerKind) -> Option<OpenLayer> {
    stack.pop_if(|layer| layer.kind == kind && layer.clips == 0)
}

#[derive(Debug)]
struct Entry {
    command: usize,
    bounds: Option<[f32; 4]>,
    reach: u32,
}

/// Derived bounds and reach by the index of the push command they belong to; stays charged until drop.
#[derive(Debug)]
pub(super) struct LayerBounds {
    /// Sorted by command.
    entries: Vec<Entry>,
    _reservation: MemoryReservation,
}

impl LayerBounds {
    /// Takes the values of one replay attempt; reach and offsets of effects are in its target pixels.
    pub(super) fn derive(
        dl: &DisplayList,
        viewport_ts: Transform2D,
        eff_scale: f32,
        target_size: [u32; 2],
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let (layers, depth) = measure(&dl.commands);
        let scene = Scene::new(dl, viewport_ts, eff_scale, target_size).filter(|_| layers > 0);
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
        if scene.walk(&mut entries, &mut stack).is_none() {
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

    fn entry(&self, command: usize) -> Option<&Entry> {
        let found = self
            .entries
            .binary_search_by_key(&command, |entry| entry.command);
        self.entries.get(found.ok()?)
    }

    /// `None` when the layer needs the whole frame or already has a hint.
    pub(super) fn get(&self, command: usize) -> Option<[f32; 4]> {
        self.entry(command)?.bounds
    }

    /// Pixels around the visible ones that a layer of any kind must keep, its own blur included; `None` when unknown.
    pub(super) fn reach(&self, command: usize) -> Option<u32> {
        Some(self.entry(command)?.reach)
    }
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

/// Turns single commands into extents for one viewport.
struct Scene<'d> {
    dl: &'d DisplayList,
    eff_scale: f32,
    /// Growth of a scene box on all sides that moves its pixel bounds by at least one pixel.
    per_px: f64,
    /// Row-major inverse of the viewport's linear part.
    inverse: [f64; 4],
    max_side: i64,
    /// The latest Boolean, because its fills, strokes and shadows follow each other.
    boolean: Option<(BooleanId, Extent)>,
}

impl<'d> Scene<'d> {
    /// `None` when pixels cannot be converted into scene units.
    fn new(
        dl: &'d DisplayList,
        viewport: Transform2D,
        eff_scale: f32,
        [width, height]: [u32; 2],
    ) -> Option<Self> {
        let linear = [viewport.m00, viewport.m01, viewport.m10, viewport.m11];
        let [a, b, c, d] = linear.map(f64::from);
        let det = a * d - b * c;
        let per_px = 1.0 / (a.abs() + b.abs()).min(c.abs() + d.abs());
        let inverse = [d / det, -b / det, -c / det, a / det];
        let usable =
            eff_scale.is_finite() && per_px.is_finite() && inverse.iter().all(|v| v.is_finite());
        usable.then_some(Self {
            dl,
            eff_scale,
            per_px,
            inverse,
            max_side: i64::from(width.max(height)),
            boolean: None,
        })
    }

    /// Fills `entries` in command order; `None` when layers and clips do not nest.
    fn walk(&mut self, entries: &mut Vec<Entry>, stack: &mut Vec<OpenLayer>) -> Option<()> {
        let dl = self.dl;
        for (command, cmd) in dl.commands.iter().enumerate() {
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
                    let radius = layer_blur_radius.unwrap_or(0.0);
                    layer.blur = self.blur_pad(radius);
                    layer.blur_reach = self.blur_support(radius);
                    for spec in bg_blurs {
                        layer.outside = layer.outside.union(self.background_blur(spec));
                        let behind = self.backdrop_support(spec.radius);
                        layer.backdrop_reach = layer.backdrop_reach.saturating_add(behind);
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
                    entry.reach = layer.reach.saturating_add(layer.blur_reach);
                    hand_on_reach(stack, &layer, entry.reach);
                    layer.inside.grown(layer.blur).union(layer.outside)
                }
                // The region only cuts the content; outside of the content the layer equals its snapshot.
                PaintCmd::PushPassThroughLayer {
                    layer_blur_radius, ..
                } => {
                    let mut layer = open_layer(entries, command, LayerKind::PassThrough);
                    let radius = layer_blur_radius.unwrap_or(0.0);
                    layer.blur = self.blur_pad(radius);
                    layer.blur_reach = self.blur_support(radius);
                    stack.push(layer);
                    continue;
                }
                PaintCmd::PopPassThroughLayer => {
                    let layer = close(stack, LayerKind::PassThrough)?;
                    let entry = entries.get_mut(layer.entry)?;
                    entry.reach = layer.reach.saturating_add(layer.blur_reach);
                    hand_on_reach(stack, &layer, entry.reach);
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
                    entries.get_mut(layer.entry)?.reach = layer.reach;
                    hand_on_reach(stack, &layer, layer.reach);
                    layer.inside
                }
                PaintCmd::FillPath {
                    path, transform, ..
                } => self.path(*path, transform),
                PaintCmd::StrokePath {
                    path,
                    transform,
                    node_size,
                    stroke,
                    ..
                } => self.stroke(*path, transform, *node_size, stroke),
                PaintCmd::BackgroundBlur { spec, .. } => self.background_blur(spec),
                PaintCmd::DropShadow {
                    source,
                    offset,
                    radius,
                    spread,
                    ..
                } => self.drop_shadow(source, *offset, *radius, *spread),
                // Never leaves its shape, but its region keeps one uncovered pixel around it.
                PaintCmd::InnerShadow { source, .. } => {
                    let shape = self.source(source);
                    shape.grown(self.px(REGION_PAD_PX))
                }
                PaintCmd::FillBoolean { bool_id, .. } => self.boolean(*bool_id),
                PaintCmd::StrokeBoolean {
                    bool_id, weight, ..
                } => {
                    let shape = self.boolean(*bool_id);
                    shape.grown(self.boolean_stroke_pad(*weight))
                }
                // The icon is an image inside exactly this rectangle, so nothing overflows it.
                PaintCmd::DrawSvgIcon {
                    transform,
                    node_size,
                    ..
                } => {
                    let [width, height] = node_size.map(|side| f64::from(side.max(1.0)));
                    Extent::mapped(transform, [0.0, 0.0, width, height])
                }
                PaintCmd::DrawInlineImage {
                    transform,
                    node_size,
                    ..
                } => {
                    let [width, height] = node_size.map(f64::from);
                    Extent::mapped(transform, [0.0, 0.0, width, height])
                }
            };
            if let Some(layer) = stack.last_mut() {
                layer.inside = layer.inside.union(touched);
                layer.reach = self.reach_after(cmd, layer.reach);
                layer.sees_below |= matches!(cmd, PaintCmd::BackgroundBlur { .. });
            }
        }
        stack.is_empty().then_some(())
    }

    /// Reach of a frame's content once `cmd`, which opens and closes no layer, is drawn on content of reach `so_far`.
    fn reach_after(&self, cmd: &PaintCmd, so_far: u32) -> u32 {
        match cmd {
            // The only commands that read what is already drawn, here and in the frames below.
            PaintCmd::BackgroundBlur { spec, .. } => {
                so_far.saturating_add(self.backdrop_support(spec.radius))
            }
            PaintCmd::DropShadow {
                offset,
                radius,
                spread,
                ..
            }
            | PaintCmd::InnerShadow {
                offset,
                radius,
                spread,
                ..
            } => {
                let px = |v: f32| scaled_effect_px(v, self.eff_scale, self.max_side);
                let moved = px(offset[0]).max(px(offset[1]));
                let own = moved.saturating_add(px(*spread));
                so_far.max(own.saturating_add(self.blur_support(*radius)))
            }
            PaintCmd::StrokeBoolean { weight, .. } => {
                so_far.max(scaled_effect_px(*weight, self.eff_scale, self.max_side))
            }
            _ => so_far,
        }
    }

    /// Pixels that a blur of `radius` may read beside the one it writes, exactly or by a pyramid.
    fn blur_support(&self, radius: f32) -> u32 {
        let sigma = clamp_effect_sigma(radius, self.eff_scale);
        let slack = if sigma > EXACT_BLUR_SIGMA {
            PYRAMID_SLACK_PX
        } else {
            0
        };
        blur_reach(sigma) + slack
    }

    /// [`Self::blur_support`] of a background blur, which first fills the holes in its backdrop.
    fn backdrop_support(&self, radius: f32) -> u32 {
        self.blur_support(radius) + self.blur_support(BACKDROP_FILL_RADIUS)
    }

    fn px(&self, pixels: f64) -> f64 {
        pixels * self.per_px
    }

    fn blur_px(&self, radius: f32) -> f64 {
        f64::from(blur_reach(clamp_effect_sigma(radius, self.eff_scale)))
    }

    /// Scene units between a shape and the edge of the region its blur works on.
    fn blur_pad(&self, radius: f32) -> f64 {
        self.px(self.blur_px(radius) + REGION_PAD_PX)
    }

    fn known_path(&self, id: PathId) -> Extent {
        match self.dl.path(id) {
            Some(_) => Extent::Empty,
            None => Extent::Unknown,
        }
    }

    fn path(&self, id: PathId, transform: &Transform2D) -> Extent {
        match self.dl.path(id) {
            None => Extent::Unknown,
            Some(path) if path.is_empty() => Extent::Empty,
            Some(path) => Extent::mapped(transform, path_local_bounds(path)),
        }
    }

    /// Over-estimates `expand_stroke_path_for_scale` and hairlines for every align, join, cap and dash.
    fn stroke(
        &self,
        path: PathId,
        transform: &Transform2D,
        node_size: [f32; 2],
        spec: &StrokeSpec,
    ) -> Extent {
        let Some(base) = self.dl.path(path) else {
            return Extent::Unknown;
        };
        if base.is_empty() {
            return Extent::Empty;
        }
        let mut local = path_local_bounds(base);
        if spec.dashed_rrect.is_some() {
            // This outline runs half a weight beside the node box instead of along the path.
            let [w, h] = node_size.map(f64::from);
            local = join(local, [w.min(0.0), h.min(0.0), w.max(0.0), h.max(0.0)]);
        }
        let weight = f64::from(spec.weight).max(0.0);
        // Inside and outside strokes are centered ones of twice the weight under a clip.
        let radius = if spec.open_shape || spec.align == StrokeAlign::Center {
            weight * 0.5
        } else {
            weight
        };
        let miter = match spec.join {
            StrokeJoin::Miter => f64::from(spec.miter_limit.max(1.0)),
            StrokeJoin::Bevel | StrokeJoin::Round => 1.0,
        };
        let arrow = match spec.cap {
            StrokeCap::LineArrow | StrokeCap::TriangleArrow => ARROW_REACH * weight.max(1.0),
            StrokeCap::None | StrokeCap::Round | StrokeCap::Square => 0.0,
        };
        // A square cap reaches sqrt(2) radii from its end point.
        let reach = (radius * miter.max(SQRT_2)).max(arrow);
        let [x0, y0, x1, y1] = local;
        let local = [x0 - reach, y0 - reach, x1 + reach, y1 + reach];
        Extent::mapped(transform, local).grown(self.px(STROKE_PAD_PX))
    }

    /// Changes only pixels inside the path, but reads up to the blur reach around it.
    fn background_blur(&self, spec: &BgBlurSpec) -> Extent {
        let shape = self.path(spec.path, &spec.transform);
        shape.grown(self.blur_pad(spec.radius))
    }

    fn source(&mut self, source: &EffectSource) -> Extent {
        match source {
            EffectSource::Path {
                path, transform, ..
            }
            | EffectSource::RoundRect {
                path, transform, ..
            } => self.path(*path, transform),
            EffectSource::Boolean(id) => self.boolean(*id),
            // The spread outline lies within the command's `spread` of the shape.
            EffectSource::SpreadPath {
                path,
                spread_path,
                transform,
                ..
            } => self
                .known_path(*spread_path)
                .union(self.path(*path, transform)),
        }
    }

    /// Union of all operands, although subtracting and intersecting cover less.
    fn boolean(&mut self, id: BooleanId) -> Extent {
        if let Some((cached, extent)) = self.boolean
            && cached == id
        {
            return extent;
        }
        let expr = self.dl.boolean(id);
        let extent = expr.map_or(Extent::Unknown, |expr| self.operand(expr, 0));
        self.boolean = Some((id, extent));
        extent
    }

    fn operand(&self, expr: &BooleanExpr, depth: usize) -> Extent {
        match expr {
            BooleanExpr::Leaf {
                path, transform, ..
            } => self.path(*path, transform),
            // The replay rejects deeper expressions.
            BooleanExpr::Combine { .. } if depth > MAX_AST_DEPTH => Extent::Unknown,
            BooleanExpr::Combine { children, .. } => {
                children.iter().fold(Extent::Empty, |all, child| {
                    all.union(self.operand(child, depth + 1))
                })
            }
        }
    }

    /// The radius rounds to whole pixels, at least one, and its region keeps one more.
    fn boolean_stroke_pad(&self, weight: f32) -> f64 {
        let pixels = f64::from(weight) * f64::from(self.eff_scale);
        self.px(pixels.clamp(0.0, self.max_side as f64) + 2.0)
    }

    /// Covers the source too, because the mask of a Boolean is cut at the frame before it is moved.
    fn drop_shadow(
        &mut self,
        source: &EffectSource,
        offset: [f32; 2],
        radius: f32,
        spread: f32,
    ) -> Extent {
        let shape = self.source(source);
        let [x, y] = offset.map(|v| f64::from(v) * f64::from(self.eff_scale));
        // The replay clamps each axis of the offset, which stays between these corners.
        let corners = [[x, 0.0], [0.0, y], [x, y]];
        let moved = |shape: Extent| {
            corners.into_iter().fold(shape, |all, corner| {
                all.union(shape.shifted(self.scene_vector(corner)))
            })
        };
        let spread = scaled_effect_i64(spread, self.eff_scale, self.max_side).unsigned_abs();
        // Boolean masks move by whole pixels, which rounds the offset by up to half a pixel.
        let pad = self.blur_px(radius) + spread as f64 + REGION_PAD_PX + 1.0;
        let masked = moved(shape).grown(self.px(pad));
        let EffectSource::RoundRect {
            rect, transform, ..
        } = source
        else {
            return masked;
        };
        // The closed form starts from its own rect, spread included, and no kernel limit cuts its radius.
        let caster = Extent::mapped(transform, rect.map(f64::from));
        let reach = tent_reach_px(radius, self.eff_scale) + REGION_PAD_PX;
        masked.union(moved(caster).grown(self.px(reach)))
    }

    /// Scene vector that the viewport turns into this pixel offset.
    fn scene_vector(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [a, b, c, d] = self.inverse;
        [a * x + b * y, c * x + d * y]
    }
}
