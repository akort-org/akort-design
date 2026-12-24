//! The shape that a frame's content casts a shadow with, recorded as a Boolean of the content's own paths.

use std::ops::Range;

use crate::error::{DesignError, DesignResult};
use crate::ir::{BooleanOp, MaskKind, NodeRecord, StrokeAlign, Transform2D};

use super::record_ctx::RecordContext;
use super::record_scene::blurred_rect_outline;
use super::record_strokes::{StrokeAlignClip, expand_stroke_path_for_scale};
use super::{
    BooleanExpr, DisplayListBuilder, EffectSource, PaintCmd, PathData, PathFillRule, PathId,
    PathVerb, Placement, ResolvedPaint, StrokeSpec,
};

/// Strokes that cast a shadow are outlined for this many pixels per unit.
const STROKE_OUTLINE_SCALE: f32 = 4.0;
/// Shapes that one silhouette may collect; merging them compares each with those before it.
const MAX_SILHOUETTE_SHAPES: usize = 4096;
/// Operands that one silhouette may leave to the replays, which rasterize each of them.
const MAX_SILHOUETTE_OPERANDS: usize = 64;
/// Units by which a shape may stick out of one that is taken to hide it.
const COVER_SLACK: f32 = 0.01;
/// Outlines with more points are never looked at as something that hides others.
const MAX_CONVEX_POINTS: usize = 16;

/// Scene box as `[min_x, min_y, max_x, max_y]`.
pub(super) type SceneBox = [f32; 4];

fn overlaps(a: SceneBox, b: SceneBox) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn join(a: SceneBox, b: SceneBox) -> SceneBox {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

pub(super) fn to_scene(ts: &Transform2D, [x, y]: [f32; 2]) -> [f32; 2] {
    [
        ts.m00 * x + ts.m01 * y + ts.m02,
        ts.m10 * x + ts.m11 * y + ts.m12,
    ]
}

/// How far `p` lies to the inner side of the edge between two corners; `None` for corners that coincide.
fn depth_behind([ax, ay]: [f32; 2], [bx, by]: [f32; 2], [px, py]: [f32; 2]) -> Option<f32> {
    let (dx, dy) = (bx - ax, by - ay);
    let length = dx.hypot(dy);
    (length > COVER_SLACK).then(|| (dx * (py - ay) - dy * (px - ax)) / length)
}

/// Convex polygon inscribed in a shape, wound so that its inside lies at positive cross products.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Convex(Vec<[f32; 2]>);

impl Convex {
    /// `None` unless `path` is a single convex contour, filled non-zero.
    pub(super) fn of(path: &PathData, rule: PathFillRule, ts: &Transform2D) -> Option<Self> {
        if rule != PathFillRule::NonZero || path.verbs.len() > MAX_CONVEX_POINTS {
            return None;
        }
        let mut corners: Vec<[f32; 2]> = Vec::with_capacity(path.verbs.len());
        // Control points with the index of the corner their curve starts from.
        let mut controls: Vec<(usize, [f32; 2])> = Vec::new();
        let mut points = path.points.iter().map(|point| to_scene(ts, *point));
        for (at, verb) in path.verbs.iter().enumerate() {
            let extra = match verb {
                PathVerb::MoveTo if at == 0 => 0,
                PathVerb::LineTo if at > 0 => 0,
                PathVerb::QuadTo if at > 0 => 1,
                PathVerb::CubicTo if at > 0 => 2,
                PathVerb::Close if at + 1 == path.verbs.len() => break,
                _ => return None,
            };
            for _ in 0..extra {
                controls.push((corners.len().checked_sub(1)?, points.next()?));
            }
            corners.push(points.next()?);
        }
        let &first = corners.first()?;
        let area: f32 = corners
            .windows(2)
            .map(|edge| {
                let [[ax, ay], [bx, by]] = [edge[0], edge[1]];
                (ax - first[0]) * (by - first[1]) - (ay - first[1]) * (bx - first[0])
            })
            .sum();
        // Also false for NaN.
        let has_area = area.abs() > COVER_SLACK;
        if !has_area {
            return None;
        }
        let side = area.signum();
        let depth = |at: usize, p: [f32; 2]| {
            let next = corners[(at + 1) % corners.len()];
            depth_behind(corners[at], next, p).map_or(0.0, |depth| depth * side)
        };
        let is_convex = (0..corners.len()).all(|at| {
            corners
                .iter()
                .all(|corner| depth(at, *corner) >= -COVER_SLACK)
        });
        // A curve must bulge outwards, or the polygon would not lie in the shape.
        let bulges = controls.iter().all(|&(at, p)| depth(at, p) <= COVER_SLACK);
        if !is_convex || !bulges {
            return None;
        }
        if side < 0.0 {
            corners.reverse();
        }
        Some(Self(corners))
    }

    pub(super) fn holds(&self, [x0, y0, x1, y1]: SceneBox) -> bool {
        let ends = self.0.iter().cycle().skip(1);
        self.0.iter().zip(ends).all(|(&from, &to)| {
            [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
                .into_iter()
                .all(|p| depth_behind(from, to, p).is_none_or(|depth| depth >= -COVER_SLACK))
        })
    }
}

/// One shape of a silhouette.
#[derive(Debug, Clone)]
struct Part {
    expr: BooleanExpr,
    bounds: SceneBox,
    convex: Option<Convex>,
}

impl Part {
    /// `None` when the path covers nothing.
    fn leaf(
        builder: &DisplayListBuilder,
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    ) -> Option<Self> {
        let data = builder.path(path).filter(|data| !data.is_empty())?;
        let [x0, y0, x1, y1] = data.bounds;
        let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        Some(Self {
            expr: BooleanExpr::Leaf {
                path,
                fill_rule,
                transform,
            },
            bounds: PathData::compute_bounds(&corners.map(|corner| to_scene(&transform, corner))),
            convex: Convex::of(data, fill_rule, &transform),
        })
    }

    fn combined(op: BooleanOp, parts: [Self; 2], bounds: SceneBox) -> Self {
        Self {
            expr: BooleanExpr::Combine {
                op,
                children: parts.map(|part| part.expr).into(),
            },
            bounds,
            convex: None,
        }
    }

    fn hides(&self, other: &Self) -> bool {
        self.expr == other.expr || self.convex.as_ref().is_some_and(|c| c.holds(other.bounds))
    }
}

/// What the parts recorded between a push and its pop are cut by.
enum Cut {
    Nothing,
    /// Without a part nothing is left of them.
    To(Option<Part>),
    OutOf(Option<Part>),
}

struct Scope {
    cut: Cut,
    parts: Vec<Part>,
    /// The parts are those of a mask, so what lies around does not hide them.
    is_mask_source: bool,
    /// How the silhouette of the parts differs from what they show.
    note: Option<&'static str>,
}

impl Scope {
    fn new(cut: Cut) -> Self {
        Self {
            cut,
            parts: Vec::new(),
            is_mask_source: false,
            note: None,
        }
    }

    fn add(&mut self, part: Part) {
        if self.parts.iter().any(|seen| seen.hides(&part)) {
            return;
        }
        if part.convex.is_some() {
            self.parts.retain(|seen| !part.hides(seen));
        }
        self.parts.push(part);
    }
}

fn unbalanced() -> DesignError {
    DesignError::Internal("a node recorded layers or clips that do not nest".to_owned())
}

/// Collects what some recorded commands cover, whatever the opacity of their paints and layers.
struct Silhouette {
    open: Vec<Scope>,
    shapes: usize,
    notes: Vec<&'static str>,
}

impl Silhouette {
    fn top(&mut self) -> DesignResult<&mut Scope> {
        self.open.last_mut().ok_or_else(unbalanced)
    }

    /// Whether something recorded so far covers `part` in every place it can show.
    fn hides(&self, part: &Part) -> bool {
        for scope in self.open.iter().rev() {
            if scope.parts.iter().any(|seen| seen.hides(part)) {
                return true;
            }
            if scope.is_mask_source {
                break;
            }
        }
        false
    }

    fn add(&mut self, part: Part) -> DesignResult<()> {
        if self.hides(&part) {
            return Ok(());
        }
        self.shapes += 1;
        self.top()?.add(part);
        Ok(())
    }

    /// Adds a shape that differs from what is shown, which only matters where nothing hides it.
    fn add_noted(&mut self, part: Part, note: &'static str) -> DesignResult<()> {
        if !self.hides(&part) {
            self.notes.push(note);
        }
        self.add(part)
    }

    /// Hands the parts of the innermost scope, cut as it says, to the scope around it.
    fn close(&mut self, builder: &mut DisplayListBuilder) -> DesignResult<()> {
        let scope = self.open.pop().ok_or_else(unbalanced)?;
        let (cut, mut parts) = (scope.cut, scope.parts);
        if !parts.is_empty() {
            self.notes.extend(scope.note);
        }
        match cut {
            Cut::Nothing | Cut::OutOf(None) => {}
            Cut::To(None) => parts.clear(),
            Cut::To(Some(clip)) => {
                parts.retain(|part| overlaps(part.bounds, clip.bounds));
                let hiding = parts.iter().position(|part| part.hides(&clip));
                if let Some(at) = hiding {
                    // Along the sides that content shares with a round clip, both decide which samples show.
                    let content = is_round_leaf(builder, &clip.expr).then(|| parts.swap_remove(at));
                    let bounds = clip.bounds;
                    parts = vec![match content {
                        Some(content) => {
                            Part::combined(BooleanOp::Intersect, [clip, content], bounds)
                        }
                        None => clip,
                    }];
                } else if !parts.iter().all(|part| clip.hides(part)) {
                    let bounds = clip.bounds;
                    let content = union_of(builder, parts)?;
                    let cut = content.map(|content| {
                        Part::combined(BooleanOp::Intersect, [clip, content], bounds)
                    });
                    parts = cut.into_iter().collect();
                }
            }
            Cut::OutOf(Some(clip)) => {
                if parts.iter().any(|part| overlaps(part.bounds, clip.bounds)) {
                    let content = union_of(builder, parts)?;
                    let cut = content.map(|content| {
                        let bounds = content.bounds;
                        Part::combined(BooleanOp::Subtract, [content, clip], bounds)
                    });
                    parts = cut.into_iter().collect();
                }
            }
        }
        for part in parts {
            self.top()?.add(part);
        }
        Ok(())
    }
}

/// One part that covers what `parts` cover; `None` without any.
///
/// Paths whose boxes do not touch become one path, so that a paragraph is not one operand per glyph.
fn union_of(builder: &mut DisplayListBuilder, parts: Vec<Part>) -> DesignResult<Option<Part>> {
    let Some(bounds) = parts.iter().map(|part| part.bounds).reduce(join) else {
        return Ok(None);
    };
    let mut groups: Vec<Vec<Part>> = Vec::new();
    let mut operands: Vec<Part> = Vec::new();
    for part in parts {
        let is_plain = matches!(
            part.expr,
            BooleanExpr::Leaf {
                fill_rule: PathFillRule::NonZero,
                ..
            }
        );
        if !is_plain {
            operands.push(part);
            continue;
        }
        let apart = |group: &&mut Vec<Part>| {
            let mut seen = group.iter();
            seen.all(|other| !overlaps(other.bounds, part.bounds))
        };
        match groups.iter_mut().find(apart) {
            Some(group) => group.push(part),
            None => groups.push(vec![part]),
        }
    }
    for group in groups {
        operands.push(merged(builder, group)?);
    }
    if operands.len() == 1 {
        return Ok(operands.pop());
    }
    Ok(Some(Part {
        expr: BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: operands.into_iter().map(|part| part.expr).collect(),
        },
        bounds,
        convex: None,
    }))
}

/// Joins leaves that do not touch each other into one path in scene units.
fn merged(builder: &mut DisplayListBuilder, mut group: Vec<Part>) -> DesignResult<Part> {
    if group.len() == 1
        && let Some(only) = group.pop()
    {
        return Ok(only);
    }
    let mut outline = PathData::empty();
    for part in &group {
        let BooleanExpr::Leaf {
            path, transform, ..
        } = &part.expr
        else {
            continue;
        };
        if let Some(data) = builder.path(*path) {
            outline.verbs.extend_from_slice(&data.verbs);
            let points = data.points.iter().map(|point| to_scene(transform, *point));
            outline.points.extend(points);
        }
    }
    outline.bounds = PathData::compute_bounds(&outline.points);
    let bounds = outline.bounds;
    Ok(Part {
        expr: BooleanExpr::Leaf {
            path: builder.push_path(outline)?,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
        },
        bounds,
        convex: None,
    })
}

fn is_painted(paint: &ResolvedPaint, opacity: f32) -> bool {
    let is_clear = paint.constant_color().is_some_and(|c| c.a <= 0.0);
    opacity > 0.0 && !is_clear
}

pub(super) fn expr_bounds(builder: &DisplayListBuilder, expr: &BooleanExpr) -> Option<SceneBox> {
    match expr {
        BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        } => Part::leaf(builder, *path, *fill_rule, *transform).map(|part| part.bounds),
        BooleanExpr::Combine { children, .. } => children
            .iter()
            .filter_map(|child| expr_bounds(builder, child))
            .reduce(join),
    }
}

/// Outline of a stroke in scene units, cut at its path as its align says.
fn stroke_parts(
    ctx: &mut RecordContext<'_>,
    base: Part,
    path: PathId,
    node_size: [f32; 2],
    stroke: &StrokeSpec,
) -> DesignResult<Vec<Part>> {
    let BooleanExpr::Leaf { transform, .. } = base.expr else {
        return Ok(Vec::new());
    };
    let Some(data) = ctx.builder.path(path).cloned() else {
        return Ok(Vec::new());
    };
    let scale = STROKE_OUTLINE_SCALE;
    let expanded = expand_stroke_path_for_scale(&data, node_size, stroke, scale, &ctx.budget)?;
    let Some(expanded) = expanded else {
        return Ok(Vec::new());
    };
    let mut parts = Vec::with_capacity(2);
    let id = ctx.builder.push_path(expanded.stroke_path)?;
    if let Some(outline) = Part::leaf(&ctx.builder, id, expanded.fill_rule, transform) {
        let bounds = outline.bounds;
        parts.push(match expanded.align_clip {
            StrokeAlignClip::None => outline,
            StrokeAlignClip::Inside => {
                let bounds = base.bounds;
                Part::combined(BooleanOp::Intersect, [outline, base], bounds)
            }
            StrokeAlignClip::Outside => {
                Part::combined(BooleanOp::Subtract, [outline, base], bounds)
            }
        });
    }
    if let Some(caps) = expanded.arrow_caps_path {
        let id = ctx.builder.push_path(caps)?;
        parts.extend(Part::leaf(
            &ctx.builder,
            id,
            PathFillRule::NonZero,
            transform,
        ));
    }
    Ok(parts)
}

/// Source of the shadows that `own_shape` and the commands in `content` cast together; `None` if they show nothing.
///
/// Figma casts them at full strength from whatever is painted at all: neither the opacity of a paint or a layer
/// nor the shadows of the content count.
pub(super) fn record_silhouette(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    own_shape: Option<EffectSource>,
    content: Range<usize>,
) -> DesignResult<Option<EffectSource>> {
    let mut found = Silhouette {
        open: vec![Scope::new(Cut::Nothing)],
        shapes: 0,
        notes: Vec::new(),
    };
    if let Some(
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
        },
    ) = own_shape
        && let Some(shape) = Part::leaf(&ctx.builder, path, fill_rule, transform)
    {
        found.add(shape)?;
    }
    for idx in content {
        // Cloned, because collecting a command may record paths of its own.
        let Some(cmd) = ctx.builder.commands.get(idx).cloned() else {
            break;
        };
        let builder = &mut ctx.builder;
        match &cmd {
            PaintCmd::FillPath {
                path,
                fill_rule,
                transform,
                paint,
                opacity,
                ..
            } => {
                if is_painted(paint, *opacity)
                    && let Some(part) = Part::leaf(builder, *path, *fill_rule, *transform)
                {
                    found.add(part)?;
                }
            }
            PaintCmd::StrokePath {
                path,
                fill_rule,
                transform,
                node_size,
                stroke,
                paint,
                opacity,
                ..
            } => {
                let base = Part::leaf(builder, *path, *fill_rule, *transform)
                    .filter(|_| is_painted(paint, *opacity));
                if let Some(base) = base {
                    let stays_inside = stroke.align == StrokeAlign::Inside && !stroke.open_shape;
                    if !(stays_inside && found.hides(&base)) {
                        for part in stroke_parts(ctx, base, *path, *node_size, stroke)? {
                            found.add(part)?;
                        }
                    }
                }
            }
            PaintCmd::FillBoolean {
                bool_id,
                paint,
                opacity,
                ..
            }
            | PaintCmd::StrokeBoolean {
                bool_id,
                paint,
                opacity,
                ..
            } => {
                let expr = usize::try_from(bool_id.0)
                    .ok()
                    .and_then(|at| builder.booleans.get(at))
                    .filter(|_| is_painted(paint, *opacity));
                if let Some(expr) = expr
                    && let Some(bounds) = expr_bounds(builder, expr)
                {
                    let part = Part {
                        expr: expr.clone(),
                        bounds,
                        convex: None,
                    };
                    match &cmd {
                        PaintCmd::StrokeBoolean { .. } => {
                            found.add_noted(part, "a Boolean's stroke counts as its fill")?;
                        }
                        _ => found.add(part)?,
                    }
                }
            }
            PaintCmd::DrawSvgIcon {
                transform,
                node_size,
                ..
            }
            | PaintCmd::DrawInlineImage {
                transform,
                node_size,
                ..
            } => {
                let (transform, [w, h]) = (*transform, *node_size);
                let id = builder.push_path(rect_path(w, h))?;
                let part = Part::leaf(builder, id, PathFillRule::NonZero, transform);
                if let Some(part) = part {
                    found.add_noted(part, "an icon or colour glyph counts as its box")?;
                }
            }
            PaintCmd::PushClip {
                path,
                fill_rule,
                transform,
                inverted,
            } => {
                let clip = Part::leaf(builder, *path, *fill_rule, *transform);
                found.open.push(Scope::new(if *inverted {
                    Cut::OutOf(clip)
                } else {
                    Cut::To(clip)
                }));
            }
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius, ..
            }
            | PaintCmd::PushPassThroughLayer {
                layer_blur_radius, ..
            } => {
                let note = layer_blur_radius.map(|_| "a blurred layer counts as a sharp one");
                found.open.push(Scope {
                    note,
                    ..Scope::new(Cut::Nothing)
                });
            }
            // The scope of a drawn mask holds its source until `BeginMaskContent`.
            PaintCmd::PushMaskGroup { kind, vector_mask } => {
                let luminance = *kind == MaskKind::Luminance;
                found.open.push(Scope {
                    is_mask_source: true,
                    note: luminance.then_some("a luminance mask counts as an alpha mask"),
                    ..Scope::new(match vector_mask {
                        Some((path, rule, ts)) => Cut::To(Part::leaf(builder, *path, *rule, *ts)),
                        None => Cut::Nothing,
                    })
                });
            }
            PaintCmd::BeginMaskContent => {
                let scope = found.open.pop().ok_or_else(unbalanced)?;
                let cut = match scope.cut {
                    Cut::Nothing => Cut::To(union_of(builder, scope.parts)?),
                    cut => cut,
                };
                found.open.push(Scope {
                    note: scope.note,
                    ..Scope::new(cut)
                });
            }
            PaintCmd::PopClip
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::PopMaskGroup => found.close(builder)?,
            PaintCmd::DropShadow { .. } => {
                let outline = blurred_rect_outline(&builder.commands, idx);
                if let Some((path, fill_rule, transform)) = outline
                    && let Some(part) = Part::leaf(builder, path, fill_rule, transform)
                {
                    found.add_noted(part, "a blurred layer counts as a sharp one")?;
                }
            }
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::BackgroundBlur { .. }
            | PaintCmd::InnerShadow { .. } => {}
        }
        if found.shapes > MAX_SILHOUETTE_SHAPES {
            return too_complex(ctx, node, found, own_shape);
        }
    }
    for note in std::mem::take(&mut found.notes) {
        let message = format!("in the shadow that the content of this frame casts, {note}");
        ctx.emit_diag("ShadowContentApproximated", node.id.as_str(), message)?;
    }
    let [Scope { parts, .. }] = &mut found.open[..] else {
        return Err(unbalanced());
    };
    let parts = std::mem::take(parts);
    let Some(whole) = union_of(&mut ctx.builder, parts)? else {
        return Ok(None);
    };
    if operands(&whole.expr) > MAX_SILHOUETTE_OPERANDS {
        found.open = vec![Scope {
            parts: vec![whole],
            ..Scope::new(Cut::Nothing)
        }];
        return too_complex(ctx, node, found, own_shape);
    }
    Ok(Some(match whole.expr {
        BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        } => EffectSource::Path {
            path,
            fill_rule,
            transform,
        },
        expr => EffectSource::Boolean(ctx.builder.push_boolean(expr)?),
    }))
}

fn is_round_leaf(builder: &DisplayListBuilder, expr: &BooleanExpr) -> bool {
    matches!(expr, BooleanExpr::Leaf { path, .. } if builder.rounded_rect(*path).is_some())
}

fn operands(expr: &BooleanExpr) -> usize {
    match expr {
        BooleanExpr::Leaf { .. } => 1,
        BooleanExpr::Combine { children, .. } => children.iter().map(operands).sum(),
    }
}

/// Lets the node's own shape cast the shadow, or the box of the content where it has none.
fn too_complex(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    found: Silhouette,
    own_shape: Option<EffectSource>,
) -> DesignResult<Option<EffectSource>> {
    let message =
        "the content that casts this shadow has too many shapes; its box casts it instead";
    ctx.emit_diag(
        "ShadowContentTooComplex",
        node.id.as_str(),
        message.to_owned(),
    )?;
    if own_shape.is_some() {
        return Ok(own_shape);
    }
    let parts = found.open.iter().flat_map(|scope| &scope.parts);
    let Some([x0, y0, x1, y1]) = parts.map(|part| part.bounds).reduce(join) else {
        return Ok(None);
    };
    let mut transform = Transform2D::identity();
    (transform.m02, transform.m12) = (x0, y0);
    let path = ctx.builder.push_path(rect_path(x1 - x0, y1 - y0))?;
    Ok(Some(EffectSource::Path {
        path,
        fill_rule: PathFillRule::NonZero,
        transform,
    }))
}

fn rect_path(w: f32, h: f32) -> PathData {
    PathData {
        verbs: vec![
            PathVerb::MoveTo,
            PathVerb::LineTo,
            PathVerb::LineTo,
            PathVerb::LineTo,
            PathVerb::Close,
        ],
        points: vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]],
        bounds: [w.min(0.0), h.min(0.0), w.max(0.0), h.max(0.0)],
        placement: Placement::Grid,
    }
}

#[cfg(test)]
mod tests {
    use super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
    use super::*;
    use crate::ir::{
        BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, NodeKind, ResolvedView, Stroke,
    };
    use crate::raster::display_list::DisplayList;

    const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

    fn shadowed(kind: NodeKind, children: &[&str], spread: f32) -> NodeRecord {
        let mut root = node("root", kind, BOX, children);
        let color = ColorRgba::default();
        let kinds = [
            EffectKind::DropShadow {
                color,
                offset_x: 0.0,
                offset_y: 1.0,
                radius: 2.0,
                spread,
                show_shadow_behind_node: false,
            },
            EffectKind::InnerShadow {
                color,
                offset_x: 0.0,
                offset_y: 1.0,
                radius: 2.0,
                spread,
            },
        ];
        root.effects = kinds
            .map(|kind| Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind,
            })
            .into();
        root
    }

    fn rect(id: &str, xywh: [f32; 4], opacity: f32) -> NodeRecord {
        let mut n = node(id, NodeKind::Rectangle, xywh, &[]);
        n.fills = vec![solid(0.5)];
        n.fills[0].opacity = opacity;
        n
    }

    fn record(nodes: Vec<NodeRecord>) -> DisplayList {
        record_root(nodes, &ResolvedView::default(), "root")
    }

    fn shadows(list: &DisplayList) -> [(EffectSource, f32); 2] {
        let found: Vec<_> = list
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCmd::DropShadow { source, spread, .. }
                | PaintCmd::InnerShadow { source, spread, .. } => Some((*source, *spread)),
                _ => None,
            })
            .collect();
        found.try_into().unwrap()
    }

    /// Scene box of a shadow that a single path casts.
    fn path_box(list: &DisplayList, source: EffectSource) -> SceneBox {
        let (EffectSource::Path {
            path, transform, ..
        }
        | EffectSource::RoundRect {
            path, transform, ..
        }) = source
        else {
            panic!("expected a path, got {source:?}");
        };
        let [x0, y0, x1, y1] = list.path(path).unwrap().bounds;
        let [[x0, y0], [x1, y1]] = [[x0, y0], [x1, y1]].map(|p| to_scene(&transform, p));
        [x0, y0, x1, y1]
    }

    #[test]
    fn content_casts_the_shadows_of_containers_without_a_fill() {
        for kind in [NodeKind::Frame, NodeKind::Instance, NodeKind::Group] {
            for clips in [true, false] {
                let mut root = shadowed(kind, &["a"], 3.0);
                root.clips_content = clips;
                // A clear fill is none at all, while the faint one of the child counts in full.
                root.fills = vec![solid(1.0)];
                root.fills[0].opacity = 0.0;
                let list = record(vec![root, rect("a", [1.0, 2.0, 10.0, 12.0], 0.25)]);
                for (source, spread) in shadows(&list) {
                    assert_eq!(
                        path_box(&list, source),
                        [11.0, 22.0, 21.0, 34.0],
                        "{kind:?}"
                    );
                    assert_eq!(spread, 0.0);
                }
                assert!(list.booleans.is_empty());
            }
        }
    }

    #[test]
    fn hidden_and_missing_content_casts_nothing() {
        for children in [vec![], vec![rect("a", [1.0, 2.0, 10.0, 12.0], 0.0)]] {
            let mut nodes = vec![shadowed(NodeKind::Frame, &["a"], 0.0)];
            nodes.extend(children);
            let list = record(nodes);
            for (source, _) in shadows(&list) {
                assert!(matches!(source, EffectSource::Path { path, .. }
                    if list.path(path).unwrap().is_empty()));
            }
        }
    }

    #[test]
    fn content_is_cut_by_the_clip_of_the_frame() {
        let mut root = shadowed(NodeKind::Frame, &["a"], 0.0);
        root.clips_content = true;
        let covering = rect("a", [-5.0, -5.0, 60.0, 50.0], 1.0);
        let list = record(vec![root.clone(), covering]);
        assert_eq!(
            path_box(&list, shadows(&list)[0].0),
            [10.0, 20.0, 50.0, 50.0]
        );

        let list = record(vec![root, rect("a", [30.0, 5.0, 20.0, 10.0], 1.0)]);
        assert!(matches!(shadows(&list)[0].0, EffectSource::Boolean(_)));
        assert!(matches!(
            list.booleans.as_slice(),
            [BooleanExpr::Combine { op: BooleanOp::Intersect, children }] if children.len() == 2
        ));
    }

    #[test]
    fn a_filled_frame_casts_what_sticks_out_of_it_too() {
        let mut root = shadowed(NodeKind::Frame, &["a"], 3.0);
        root.fills = vec![solid(1.0)];
        let own_box = [10.0, 20.0, 50.0, 50.0];
        let inside = record(vec![root.clone(), rect("a", [1.0, 2.0, 10.0, 12.0], 1.0)]);
        assert_eq!(path_box(&inside, shadows(&inside)[0].0), own_box);

        let sticking_out = rect("a", [0.0, 20.0, 60.0, 40.0], 1.0);
        let list = record(vec![root.clone(), sticking_out.clone()]);
        assert_eq!(
            command_tags(&list),
            [
                "begin", "drop", "fill", "begin", "fill", "end", "inner", "end"
            ]
        );
        let [drop, inner] = shadows(&list);
        assert_eq!(drop, inner);
        assert!(matches!(drop, (EffectSource::Boolean(_), 0.0)));
        assert!(matches!(
            list.booleans.as_slice(),
            [BooleanExpr::Combine { op: BooleanOp::Union, children }] if children.len() == 2
        ));

        root.clips_content = true;
        let list = record(vec![root, sticking_out]);
        assert_eq!(path_box(&list, shadows(&list)[0].0), own_box);
        assert_eq!(shadows(&list)[0].1, 3.0);
    }

    #[test]
    fn strokes_of_an_unfilled_frame_cast_its_shadow() {
        let mut root = shadowed(NodeKind::Frame, &[], 0.0);
        root.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 2.0,
            align: StrokeAlign::Inside,
            ..Stroke::default()
        }];
        let list = record(vec![root]);
        assert!(matches!(shadows(&list)[0].0, EffectSource::Boolean(_)));
        let codes: Vec<_> = list.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.is_empty(), "both come from the lattice: {codes:?}");
    }

    #[test]
    fn shapes_apart_from_each_other_become_one_path() {
        let names = ["a", "b", "c"];
        let mut nodes = vec![shadowed(NodeKind::Frame, &names, 0.0)];
        for (id, x) in names.into_iter().zip([0.0, 10.0, 20.0]) {
            nodes.push(rect(id, [x, 3.0, 5.0, 5.0], 1.0));
        }
        let list = record(nodes);
        let (source, _) = shadows(&list)[0];
        assert_eq!(path_box(&list, source), [10.0, 23.0, 35.0, 28.0]);
        assert!(list.booleans.is_empty());
    }

    #[test]
    fn spread_keeps_round_corners_round_and_square_ones_square() {
        let mut root = shadowed(NodeKind::Frame, &[], 4.0);
        root.fills = vec![solid(1.0)];
        root.clips_content = true;
        let list = record(vec![root.clone()]);
        assert!(shadows(&list).iter().all(|(source, spread)| {
            matches!(source, EffectSource::RoundRect { radius: 0.0, .. }) && *spread == 4.0
        }));

        root.corner_radii = CornerRadii {
            bottom_left: 0.0,
            ..CornerRadii::uniform(8.0)
        };
        let list = record(vec![root]);
        // The drop shadow grows by the spread, and the hole of the inner one shrinks.
        let outlines = [
            ([-4.0, -4.0, 44.0, 34.0], [8.0, -4.0], [-4.0, 34.0]),
            ([4.0, 4.0, 36.0, 26.0], [8.0, 4.0], [4.0, 26.0]),
        ];
        for ((source, spread), (bounds, shoulder, square)) in
            shadows(&list).into_iter().zip(outlines)
        {
            assert_eq!(spread, 4.0);
            let EffectSource::SpreadPath { spread_path, .. } = source else {
                panic!("expected an outline of its own, got {source:?}");
            };
            let outline = list.path(spread_path).unwrap();
            let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
            assert!(near(&outline.bounds, &bounds), "{:?}", outline.bounds);
            for corner in [shoulder, square] {
                assert!(
                    outline.points.iter().any(|p| near(p, &corner)),
                    "{corner:?}"
                );
            }
        }
    }

    #[test]
    fn only_convex_outlines_hide_what_lies_inside_them() {
        let identity = Transform2D::identity();
        let convex = |path: &PathData| Convex::of(path, PathFillRule::NonZero, &identity);
        let square = rect_path(10.0, 10.0);
        let outline = convex(&square).unwrap();
        assert!(outline.holds([0.0, 0.0, 10.0, 10.0]));
        assert!(!outline.holds([5.0, 5.0, 11.0, 6.0]));
        assert!(Convex::of(&square, PathFillRule::EvenOdd, &identity).is_none());

        let mut flipped = identity;
        flipped.m00 = -1.0;
        let outline = Convex::of(&square, PathFillRule::NonZero, &flipped).unwrap();
        assert!(outline.holds([-9.0, 1.0, -1.0, 9.0]));
        assert!(!outline.holds([1.0, 1.0, 9.0, 9.0]));

        let mut dented = rect_path(10.0, 10.0);
        dented.points[2] = [2.0, 2.0];
        assert!(convex(&dented).is_none());
    }
}
