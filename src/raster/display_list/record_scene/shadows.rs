use std::f32::consts::TAU;

use tiny_skia::Transform;

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, BooleanOp, CornerRadii, EffectKind, NodeKind, NodeRecord, StrokeAlign, Transform2D,
};
use crate::raster::corner_radii::clamp_corner_radii;
use crate::raster::raster_shadow::is_exact_radius;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;
use super::super::record_strokes::{PreparedNodeStrokes, emit_node_strokes};
use super::super::{
    BooleanExpr, BooleanId, EffectSource, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint,
};
use super::child_boxes::is_rect;
use super::closed_form::{
    Content, ShadowShape, ShadowSide, closed_form_rect, fades_without_spread, visible_strokes,
};
use super::cutouts::Cutout;
use super::fading::{has_blurred_unspread_drop_shadow, note_fading_fill, note_fading_image};
use super::undrawn::effect_name;
use super::{NodeFrame, ShapePath};

/// A longer spread grows coverage by a square; its corners lie far outside of any canvas.
const MAX_SPREAD_OUTLINE: f32 = 10_000.0;

/// What the shadows of a node are cast by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShadowBody {
    /// Its geometry; nothing sticks out of it.
    Shape,
    /// Its geometry and whatever its children show beyond it.
    ShapeAndContent,
    /// Its children and strokes alone, or the letters of a text.
    Content,
}

pub(super) fn shadow_body(node: &NodeRecord, shape: &ShapePath) -> ShadowBody {
    if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
        ShadowBody::Content
    } else if !is_container(node) {
        ShadowBody::Shape
    } else if !has_visible_fill(node) || !shape.exists() {
        ShadowBody::Content
    } else if node.clips_content {
        ShadowBody::Shape
    } else {
        ShadowBody::ShapeAndContent
    }
}

/// How far the visible strokes of a node reach out of its outline and into it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct StrokeReach {
    out: f32,
    inside: f32,
}

/// What a node casts its drop shadows with besides its outline, if nothing of its children shows outside of that.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum PaintedCaster {
    /// The outline and strokes that leave it.
    ShapeAndStrokes(StrokeReach),
    /// The strokes alone, as there is no fill.
    Strokes(StrokeReach),
}

/// `None` for nodes whose outline casts the shadow alone, and for frames that let their children cast it too.
pub(super) fn painted_caster(node: &NodeRecord, shape: &ShapePath) -> Option<PaintedCaster> {
    let hides_children = !is_container(node) || takes_spread(node);
    if !hides_children || !shape.exists() {
        return None;
    }
    let mut reach = StrokeReach {
        out: 0.0,
        inside: 0.0,
    };
    let sides = node
        .stroke_weights
        .map(|s| [s.top, s.right, s.bottom, s.left]);
    let width_scale = node
        .stroke_look
        .as_deref()
        .map_or(1.0, crate::ir::StrokeLook::max_width_scale);
    let wave_wiggle = crate::raster::paint::active_wave_wiggle(node.stroke_look.as_deref());
    for stroke in visible_strokes(node) {
        let weights = sides.unwrap_or([stroke.weight; 4]);
        let weight = weights.into_iter().fold(0.0, f32::max) * width_scale;
        let wave_amp = if sides.is_none() && stroke.weight.is_finite() && stroke.weight > 0.0 {
            wave_wiggle * stroke.weight
        } else {
            0.0
        };
        let (out, inside) = match stroke.align {
            StrokeAlign::Inside => (0.0, weight + wave_amp),
            StrokeAlign::Center => (weight / 2.0 + wave_amp, weight / 2.0 + wave_amp),
            StrokeAlign::Outside => (weight + wave_amp, 0.0),
        };
        reach.out = reach.out.max(out);
        reach.inside = reach.inside.max(inside);
    }
    if has_visible_fill(node) || (node.kind == NodeKind::Image && node.image_asset.is_some()) {
        let fading_inside = reach.inside > 0.0
            && fades_without_spread(node, 0.0)
            && has_blurred_unspread_drop_shadow(node);
        (reach.out > 0.0 || fading_inside).then_some(PaintedCaster::ShapeAndStrokes(reach))
    } else {
        (reach.out + reach.inside > 0.0).then_some(PaintedCaster::Strokes(reach))
    }
}

/// The source to record now; that of `Content` is empty until its silhouette is known.
pub(super) fn shadow_source(
    ctx: &mut RecordContext<'_>,
    body: ShadowBody,
    shape: &mut ShapePath,
    transform: Transform2D,
) -> DesignResult<Option<EffectSource>> {
    if body != ShadowBody::Content {
        return shape.effect_source(ctx, transform);
    }
    empty_source(ctx, transform).map(Some)
}

/// Casts nothing.
pub(super) fn empty_source(
    ctx: &mut RecordContext<'_>,
    transform: Transform2D,
) -> DesignResult<EffectSource> {
    Ok(EffectSource::Path {
        path: ctx.builder.push_path(PathData::empty())?,
        fill_rule: PathFillRule::NonZero,
        transform,
    })
}

pub(super) fn record_node_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
    shape: &mut ShapePath,
    prepared: Option<PreparedNodeStrokes>,
) -> DesignResult<()> {
    let Some(prepared) = prepared.filter(|_| !node.strokes.is_empty()) else {
        return Ok(());
    };
    let shape_ref = shape.recorded(ctx)?;
    let NodeFrame { world_ts, w, h, .. } = frame;
    emit_node_strokes(ctx, node, world_ts, w, h, shape_ref, prepared)
}

pub(super) fn is_frame(node: &NodeRecord) -> bool {
    matches!(
        node.kind,
        NodeKind::Frame
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Section
    )
}

pub(super) fn is_container(node: &NodeRecord) -> bool {
    is_frame(node) || node.kind == NodeKind::Group
}

pub(super) fn is_unclipped_frame(node: &NodeRecord) -> bool {
    !node.clips_content && is_frame(node)
}

/// Is there a drop shadow that is not drawn behind the node?
pub(super) fn hides_shadow(node: &NodeRecord) -> bool {
    has_visible_effect(node, |kind| {
        matches!(
            kind,
            EffectKind::DropShadow {
                show_shadow_behind_node: false,
                ..
            }
        )
    })
}

pub(super) fn has_visible_fill(node: &NodeRecord) -> bool {
    node.fills.iter().any(is_visible_paint)
}

/// Only rectangles, ellipses and filled frames that clip spread their shadow; layout bounds keep the full spread all the same.
///
/// Figma stores a spread on other shapes too, but draws the same pixels as without one.
pub(crate) fn painted_spread(node: &NodeRecord, spread: f32) -> f32 {
    if takes_spread(node) { spread } else { 0.0 }
}

fn takes_spread(node: &NodeRecord) -> bool {
    match node.kind {
        NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Image | NodeKind::Ellipse => {
            true
        }
        _ => is_frame(node) && node.clips_content && has_visible_fill(node),
    }
}

/// Has the node an outline that Figma draws anew for a spread? Not the part of an ellipse.
fn grows_whole(node: &NodeRecord) -> bool {
    takes_spread(node) && (node.kind != NodeKind::Ellipse || has_round_outline(node))
}

/// Is the node a rounded rectangle or an ellipse, whose spread keeps it round?
pub(crate) fn has_round_outline(node: &NodeRecord) -> bool {
    let radii = node.corner_radii;
    let radii = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    match node.kind {
        NodeKind::Ellipse => node.ellipse_arc.is_none_or(|arc| {
            arc.inner_radius <= 1e-4 && (arc.end_angle - arc.start_angle).abs() >= TAU - 1e-3
        }),
        NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Image => {
            radii.iter().any(|r| *r > 1e-4)
        }
        _ => is_frame(node) && radii.iter().any(|r| *r > 1e-4),
    }
}

/// The outline of a node that is grown by `outset` (or shrunk, if negative), as Figma draws it:
/// each radius changes by the same amount, square corners stay square, and round ones are cubics and no circles.
///
/// `None` for a part of an ellipse, for sizes out of all proportion, and where nothing is left.
fn grown_outline(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    size: [f32; 2],
    outset: f32,
) -> DesignResult<Option<PathId>> {
    if grows_whole(node) {
        resized_outline(ctx, node, size, outset)
    } else {
        Ok(None)
    }
}

/// Like [`grown_outline`], and a part of an ellipse stays the same part of the larger one: its angles and the share of its hole.
fn resized_outline(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    [w, h]: [f32; 2],
    outset: f32,
) -> DesignResult<Option<PathId>> {
    if !(takes_spread(node) && outset.is_finite() && outset.abs() <= MAX_SPREAD_OUTLINE) {
        return Ok(None);
    }
    let radius = |r: f32| if r > 1e-4 { (r + outset).max(0.0) } else { 0.0 };
    let radii = clamp_corner_radii(w, h, node.corner_radii);
    let grown = NodeRecord {
        kind: node.kind,
        corner_radii: CornerRadii {
            top_left: radius(radii.top_left),
            top_right: radius(radii.top_right),
            bottom_right: radius(radii.bottom_right),
            bottom_left: radius(radii.bottom_left),
        },
        corner_smoothing: node.corner_smoothing,
        ellipse_arc: node.ellipse_arc,
        ..NodeRecord::default()
    };
    let (w, h) = (w + 2.0 * outset, h + 2.0 * outset);
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    let outline = ctx.build_node_path_for_ctx(&grown, w, h)?;
    let moved =
        outline.and_then(|path| path.transform(Transform::from_translate(-outset, -outset)));
    moved.map(|path| ctx.push_skia_path(&path)).transpose()
}

/// Gives a shape the outline that its spread grows it to.
fn spread_source(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    size: [f32; 2],
    shadow: ShadowShape,
) -> DesignResult<EffectSource> {
    let outset = shadow.side.outset(painted_spread(node, shadow.spread));
    let EffectSource::Path {
        path,
        fill_rule,
        transform,
    } = source
    else {
        return Ok(source);
    };
    // False for NaN and infinity too, which the replays count as no spread.
    if !(outset.is_finite() && outset != 0.0) {
        return Ok(source);
    }
    let [w, h] = size;
    if shadow.is_blurred() && (w + 2.0 * outset <= 0.0 || h + 2.0 * outset <= 0.0) {
        // A rect without area: such a drop shadow is empty, and an inner one covers all.
        return Ok(EffectSource::RoundRect {
            path,
            rect: [w / 2.0, h / 2.0, w / 2.0, h / 2.0],
            radius: 0.0,
            is_circle: false,
            fill_rule,
            transform,
        });
    }
    Ok(match resized_outline(ctx, node, size, outset)? {
        Some(spread_path) => EffectSource::SpreadPath {
            path,
            spread_path,
            fill_rule,
            transform,
        },
        None => source,
    })
}

pub(super) fn has_visible_effect(
    node: &NodeRecord,
    matches_kind: impl Fn(&EffectKind) -> bool,
) -> bool {
    node.effects
        .iter()
        .any(|e| e.visible && matches_kind(&e.kind))
}

/// A recorded shadow command and the effect of its node that it draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RecordedShadow {
    command: usize,
    effect: usize,
}

/// Reports a blurred effect of the one radius for which the lattice is not known to equal Figma's.
pub(super) fn report_gaussian(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    effect: usize,
) -> DesignResult<()> {
    let kind = node.effects.get(effect).map(|e| &e.kind);
    let Some(name) = kind.and_then(effect_name) else {
        return Ok(());
    };
    let message = format!(
        "effect {} ({name}) is blurred with a kernel that only comes close to Figma's",
        effect + 1
    );
    ctx.emit_diag("BlurKernelApproximation", node.id.as_str(), message)
}

/// Reports the inner shadows of strokes that surround no outline.
pub(super) fn report_inner_shadows_of_lines(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    is_stroked: bool,
) -> DesignResult<()> {
    for (effect, drawn) in node.effects.iter().enumerate() {
        if is_stroked && drawn.visible && matches!(drawn.kind, EffectKind::InnerShadow { .. }) {
            let message = format!(
                "effect {} (inner shadow) is not drawn, because this layer has strokes but no outline",
                effect + 1
            );
            ctx.emit_diag("UndrawnEffect", node.id.as_str(), message)?;
        }
    }
    Ok(())
}

/// Names the one shape that casts each of the drop shadows of a node without a fill, which never spread.
pub(super) fn settle_lone_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    lone: EffectSource,
    shadows: &[RecordedShadow],
) -> DesignResult<()> {
    for &RecordedShadow { command, effect } in shadows {
        let shadow = node.effects.get(effect).and_then(ShadowShape::of);
        let is_blurred = shadow.is_some_and(|shadow| shadow.is_blurred());
        let source = match lone {
            EffectSource::RoundRect {
                path,
                fill_rule,
                transform,
                ..
            } if !is_blurred => EffectSource::Path {
                path,
                fill_rule,
                transform,
            },
            lone => lone,
        };
        ctx.builder.set_shadow_source(command, source)?;
    }
    Ok(())
}

/// Names what casts each of `shadows`, once `source` and `content` are known.
pub(super) fn settle_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    own_shape: Option<EffectSource>,
    (size, node_transform): ([f32; 2], Transform2D),
    content: Content,
    shadows: &[RecordedShadow],
) -> DesignResult<()> {
    for &RecordedShadow { command, effect } in shadows {
        let recorded = node.effects.get(effect).and_then(ShadowShape::of);
        let Some(shadow) = recorded else {
            continue;
        };
        let outline = match content {
            Content::ClippedWithHidden => own_shape.unwrap_or(source),
            _ => source,
        };
        if let EffectSource::Path {
            path,
            fill_rule,
            transform,
        } = outline
            && let Some(form) = closed_form_rect(node, size, transform, content, shadow)
        {
            if shadow.side == ShadowSide::Drop {
                note_fading_image(ctx, node, path, (size, node_transform))?;
            }
            let new = EffectSource::RoundRect {
                path,
                rect: form.rect,
                radius: form.radius,
                fill_rule,
                transform,
                is_circle: form.is_circle,
            };
            ctx.builder.set_shadow_source(command, new)?;
            continue;
        }
        if shadow.side == ShadowSide::Drop {
            if shadow.is_blurred() {
                note_fading_fill(
                    ctx,
                    node,
                    source,
                    (size, node_transform),
                    (effect, shadow.spread),
                )?;
            } else if let EffectSource::Path { path, .. } = source {
                note_fading_image(ctx, node, path, (size, node_transform))?;
            }
        }
        let new = spread_source(ctx, node, source, size, shadow)?;
        ctx.builder.set_shadow_source(command, new)?;
        if shadow.is_blurred() && !is_exact_radius(shadow.radius) {
            report_gaussian(ctx, node, effect)?;
        }
    }
    Ok(())
}

/// Names what casts the drop shadows of a node with strokes that count: `silhouette` is what they and its fill cover.
pub(super) fn settle_stroked_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    caster: PaintedCaster,
    silhouette: EffectSource,
    (size, transform): ([f32; 2], Transform2D),
    shadows: &[RecordedShadow],
) -> DesignResult<()> {
    for &RecordedShadow { command, effect } in shadows {
        let Some(shadow) = node.effects.get(effect).and_then(ShadowShape::of) else {
            continue;
        };
        if let Some((source, spread)) =
            stroked_closed_form(ctx, node, caster, (size, transform), shadow)?
        {
            ctx.builder
                .set_drop_shadow(command, source, spread, false)?;
            continue;
        }
        let spread = painted_spread(node, shadow.spread);
        let has_spread = spread.is_finite() && spread != 0.0;
        let grown = if has_spread {
            spread_strokes(ctx, node, caster, size, transform, spread)?
        } else {
            None
        };
        if has_spread && (grown.is_none() || !has_plain_strokes(node)) {
            let message = format!(
                "effect {} (drop shadow) has a spread, which is drawn as around a solid stroke of one weight or left out",
                effect + 1
            );
            ctx.emit_diag("ShadowSpreadApproximated", node.id.as_str(), message)?;
        }
        let source = grown.unwrap_or(silhouette);
        if shadow.is_blurred() && matches!(caster, PaintedCaster::ShapeAndStrokes(_)) {
            note_fading_fill(
                ctx,
                node,
                source,
                (size, transform),
                (effect, shadow.spread),
            )?;
        }
        // The outlines hold the spread already; next to one it only sizes regions.
        let spread = match source {
            EffectSource::SpreadPath { .. } => spread,
            _ => 0.0,
        };
        let is_cut_by_clip = matches!(caster, PaintedCaster::Strokes(_)) && grows_whole(node);
        ctx.builder
            .set_drop_shadow(command, source, spread, is_cut_by_clip)?;
        if shadow.is_blurred() && !is_exact_radius(shadow.radius) {
            report_gaussian(ctx, node, effect)?;
        }
    }
    Ok(())
}

/// Lets the inner shadows of a node without a fill fall into `silhouette`, which is what its strokes cover.
pub(super) fn settle_shadows_in_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    caster: PaintedCaster,
    silhouette: EffectSource,
    (size, transform): ([f32; 2], Transform2D),
    shadows: &[RecordedShadow],
) -> DesignResult<()> {
    for &RecordedShadow { command, effect } in shadows {
        let Some(shadow) = node.effects.get(effect).and_then(ShadowShape::of) else {
            continue;
        };
        let spread = painted_spread(node, shadow.spread);
        let has_spread = spread.is_finite() && spread != 0.0;
        let shrunk = if shadow.is_blurred() && has_spread && has_plain_strokes(node) {
            spread_strokes_inner(ctx, node, caster, silhouette, (size, transform), -spread)?
        } else {
            None
        };
        let source = shrunk.unwrap_or(silhouette);
        ctx.builder.set_shadow_source(command, source)?;
        if has_spread && shrunk.is_none() {
            let drawn = if shadow.is_blurred() {
                "is left out"
            } else {
                "only comes close to Figma's"
            };
            let message = format!(
                "the spread of effect {} (inner shadow) in the strokes of this layer {drawn}",
                effect + 1
            );
            ctx.emit_diag("ShadowSpreadApproximated", node.id.as_str(), message)?;
        }
        if shadow.is_blurred() {
            ctx.builder.set_shadow_spread(command, 0.0)?;
        }
        if shadow.is_blurred() && !is_exact_radius(shadow.radius) {
            report_gaussian(ctx, node, effect)?;
        }
    }
    Ok(())
}

fn source_as_boolean(
    ctx: &mut RecordContext<'_>,
    source: EffectSource,
) -> DesignResult<Option<BooleanId>> {
    match source {
        EffectSource::Boolean(id) => Ok(Some(id)),
        EffectSource::Path {
            path,
            fill_rule,
            transform,
        } => Ok(Some(ctx.builder.push_boolean(BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        })?)),
        _ => Ok(None),
    }
}

/// Shrinks or grows both edges of a stroke ring by `outset` (`-spread`) for a blurred inner shadow.
fn spread_strokes_inner(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    caster: PaintedCaster,
    silhouette: EffectSource,
    (size, transform): ([f32; 2], Transform2D),
    outset: f32,
) -> DesignResult<Option<EffectSource>> {
    let PaintedCaster::Strokes(reach) = caster else {
        return Ok(None);
    };
    let outer_outset = reach.out + outset;
    let hole_outset = -(reach.inside + outset);
    if !(grows_whole(node)
        && outer_outset.is_finite()
        && hole_outset.is_finite()
        && outer_outset.abs() <= MAX_SPREAD_OUTLINE)
    {
        return Ok(None);
    }
    let Some(own) = source_as_boolean(ctx, silhouette)? else {
        return Ok(None);
    };
    let fill_rule = PathFillRule::NonZero;
    let empty_leaf = |ctx: &mut RecordContext<'_>| -> DesignResult<BooleanId> {
        let path = ctx.builder.push_path(PathData::empty())?;
        ctx.builder.push_boolean(BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        })
    };
    let cast = if reach.out + reach.inside + 2.0 * outset <= 0.0 {
        empty_leaf(ctx)?
    } else if let Some(outer) = grown_outline(ctx, node, size, outer_outset)? {
        match grown_outline(ctx, node, size, hole_outset)? {
            Some(hole) => {
                let children = [outer, hole].map(|path| BooleanExpr::Leaf {
                    path,
                    fill_rule,
                    transform,
                });
                ctx.builder.push_boolean(BooleanExpr::Combine {
                    op: BooleanOp::Subtract,
                    children: children.into(),
                })?
            }
            None => ctx.builder.push_boolean(BooleanExpr::Leaf {
                path: outer,
                fill_rule,
                transform,
            })?,
        }
    } else {
        empty_leaf(ctx)?
    };
    Ok(Some(EffectSource::SpreadBoolean { own, cast }))
}

/// The closed form of a filled rectangle that solid strokes make larger, and its spread.
fn stroked_closed_form(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    caster: PaintedCaster,
    ([w, h], transform): ([f32; 2], Transform2D),
    shadow: ShadowShape,
) -> DesignResult<Option<(EffectSource, f32)>> {
    let PaintedCaster::ShapeAndStrokes(StrokeReach { out, .. }) = caster else {
        return Ok(None);
    };
    if !has_plain_strokes(node) {
        return Ok(None);
    }
    let radius = |r: f32| if r > 1e-4 { r + out } else { 0.0 };
    let radii = node.corner_radii;
    let grown = NodeRecord {
        strokes: Vec::new(),
        corner_radii: CornerRadii {
            top_left: radius(radii.top_left),
            top_right: radius(radii.top_right),
            bottom_right: radius(radii.bottom_right),
            bottom_left: radius(radii.bottom_left),
        },
        ..node.clone()
    };
    let size = [w + 2.0 * out, h + 2.0 * out];
    let form = closed_form_rect(&grown, size, transform, Content::NoneShown, shadow);
    let Some(form) = form else {
        return Ok(None);
    };
    let Some(path) = grown_outline(ctx, node, [w, h], out)? else {
        return Ok(None);
    };
    let source = EffectSource::RoundRect {
        path,
        rect: form.rect.map(|edge| edge - out),
        radius: form.radius,
        fill_rule: PathFillRule::NonZero,
        transform,
        is_circle: form.is_circle,
    };
    Ok(Some((source, form.spread)))
}

/// Notes on each of `shadows` that a picture casts it: the draws in `commands` and `others` if they are several, or one that Figma draws as a picture.
///
/// The letters of a text are one draw. Read from Figma's cells `cs-one-*` and `cs-two-*`, and sds 56:15608.
pub(super) fn mark_layered(
    ctx: &mut RecordContext<'_>,
    commands: std::ops::Range<usize>,
    others: usize,
    shadows: &[RecordedShadow],
) {
    let draws = ctx.builder.commands.get(commands).unwrap_or_default();
    let is_draw = |cmd: &&PaintCmd| {
        matches!(
            cmd,
            PaintCmd::FillPath { .. }
                | PaintCmd::StrokePath { .. }
                | PaintCmd::FillBoolean { .. }
                | PaintCmd::StrokeBoolean { .. }
                | PaintCmd::DrawSvgIcon { .. }
                | PaintCmd::DrawInlineImage { .. }
        )
    };
    // Open: there the frame has a round clip and its child an image, and no golden tells which of them makes the picture.
    let is_picture = |cmd: &PaintCmd| match cmd {
        PaintCmd::FillPath { paint, .. } => {
            matches!(
                paint,
                ResolvedPaint::Image { .. } | ResolvedPaint::Pattern { .. }
            )
        }
        PaintCmd::PushClip { path, .. } => {
            let outline = ctx.builder.path(*path);
            !outline.is_some_and(is_rect)
        }
        _ => false,
    };
    let is_layered =
        draws.iter().filter(is_draw).count() + others > 1 || draws.iter().any(is_picture);
    if is_layered {
        for shadow in shadows {
            ctx.builder.mark_layered_shadow(shadow.command);
        }
    }
}

/// Whether one weight holds for a whole solid stroke.
fn has_plain_strokes(node: &NodeRecord) -> bool {
    let sides = node.stroke_weights;
    let is_even = sides.is_none_or(|s| s.top == s.right && s.top == s.bottom && s.top == s.left);
    let has_var_width = node
        .stroke_look
        .as_deref()
        .is_some_and(crate::ir::StrokeLook::has_variable_width);
    let has_wave = crate::raster::paint::node_has_active_wavering(node);
    is_even
        && !has_var_width
        && !has_wave
        && visible_strokes(node).all(|stroke| stroke.dash_pattern.is_empty())
}

/// What a node with strokes casts with a spread, which also narrows the hole of a ring; `None` if that is no outline.
fn spread_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    caster: PaintedCaster,
    size: [f32; 2],
    transform: Transform2D,
    spread: f32,
) -> DesignResult<Option<EffectSource>> {
    let fill_rule = PathFillRule::NonZero;
    let (PaintedCaster::ShapeAndStrokes(reach) | PaintedCaster::Strokes(reach)) = caster;
    let Some(outer) = grown_outline(ctx, node, size, reach.out + spread)? else {
        return Ok(None);
    };
    if let PaintedCaster::ShapeAndStrokes(_) = caster {
        let own = grown_outline(ctx, node, size, reach.out)?;
        return Ok(own.map(|path| EffectSource::SpreadPath {
            path,
            spread_path: outer,
            fill_rule,
            transform,
        }));
    }
    let Some(hole) = grown_outline(ctx, node, size, -(reach.inside + spread))? else {
        return Ok(Some(EffectSource::Path {
            path: outer,
            fill_rule,
            transform,
        }));
    };
    let children = [outer, hole].map(|path| BooleanExpr::Leaf {
        path,
        fill_rule,
        transform,
    });
    let ring = ctx.builder.push_boolean(BooleanExpr::Combine {
        op: BooleanOp::Subtract,
        children: children.into(),
    })?;
    Ok(Some(EffectSource::Boolean(ring)))
}

/// What hides the shadow of a node with strokes and no fill: all that lies within their outer edge.
pub(super) fn stroked_cutout(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    shape: &mut ShapePath,
    caster: PaintedCaster,
    size: [f32; 2],
) -> DesignResult<Option<(PathId, PathFillRule)>> {
    let PaintedCaster::Strokes(reach) = caster else {
        return Ok(None);
    };
    if grows_whole(node)
        && let Some(path) = grown_outline(ctx, node, size, reach.out)?
    {
        return Ok(Some((path, PathFillRule::NonZero)));
    }
    if shape.is_closed() {
        shape.recorded(ctx)
    } else {
        Ok(None)
    }
}

fn source_transform(source: EffectSource) -> Transform2D {
    match source {
        EffectSource::Path { transform, .. }
        | EffectSource::RoundRect { transform, .. }
        | EffectSource::SpreadPath { transform, .. } => transform,
        EffectSource::Boolean(_) | EffectSource::SpreadBoolean { .. } => Transform2D::identity(),
    }
}

pub(in crate::raster::display_list) fn record_drop_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    size: [f32; 2],
) -> DesignResult<()> {
    let shadows = push_drop_shadows(ctx, node, source, &[], None)?;
    settle_shadows(
        ctx,
        node,
        source,
        None,
        (size, source_transform(source)),
        Content::NoneShown,
        &shadows,
    )
}

/// Whether the visible drop shadows all blend normally, so an unclipped container with children can isolate them first.
pub(super) fn blends_shadows(node: &NodeRecord) -> bool {
    let mut blend_modes = node.effects.iter().filter_map(|effect| {
        let is_shadow = matches!(effect.kind, EffectKind::DropShadow { .. });
        (effect.visible && is_shadow).then_some(effect.blend_mode)
    });
    // Another mode needs the page.
    let is_plain = |mode| matches!(mode, BlendMode::Normal | BlendMode::PassThrough);
    blend_modes.clone().next().is_some() && blend_modes.all(is_plain)
}

/// Whether a drop shadow on a `ClippedWithHidden` frame takes the parent-only closed form (so child cutouts do not apply).
pub(super) fn uses_parent_only_closed_form(
    node: &NodeRecord,
    size: [f32; 2],
    transform: Transform2D,
    effect: &crate::ir::Effect,
) -> bool {
    ShadowShape::of(effect).is_some_and(|shadow| {
        closed_form_rect(node, size, transform, Content::ClippedWithHidden, shadow).is_some()
    })
}

/// Records the drop shadows for [`settle_shadows`].
pub(super) fn push_drop_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    cutouts: &[Cutout],
    parent_only: Option<([f32; 2], Transform2D)>,
) -> DesignResult<Vec<RecordedShadow>> {
    let mut recorded = Vec::new();
    for (effect, drawn) in node.effects.iter().enumerate().filter(|(_, e)| e.visible) {
        if let EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node,
        } = drawn.kind
        {
            let skips_cutouts = show_shadow_behind_node
                || parent_only
                    .is_some_and(|(size, ts)| uses_parent_only_closed_form(node, size, ts, drawn));
            let cutouts = if skips_cutouts { &[] } else { cutouts };
            for cutout in cutouts {
                ctx.builder.push_cmd(PaintCmd::PushClip {
                    path: cutout.path,
                    fill_rule: cutout.fill_rule,
                    transform: cutout.transform,
                    inverted: true,
                })?;
            }
            let command = ctx.builder.push_cmd(PaintCmd::DropShadow {
                source,
                color,
                offset: [offset_x, offset_y],
                radius,
                spread: painted_spread(node, spread),
                show_behind_node: show_shadow_behind_node,
                blend_mode: drawn.blend_mode,
                is_layered: false,
            })?;
            recorded.push(RecordedShadow { command, effect });
            for _ in cutouts {
                ctx.builder.push_cmd(PaintCmd::PopClip)?;
            }
        }
    }
    Ok(recorded)
}

pub(in crate::raster::display_list) fn record_inner_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    size: [f32; 2],
) -> DesignResult<()> {
    let shadows = push_inner_shadows(ctx, node, source)?;
    settle_shadows(
        ctx,
        node,
        source,
        None,
        (size, source_transform(source)),
        Content::NoneShown,
        &shadows,
    )
}

/// Records the inner shadows for [`settle_shadows`].
pub(super) fn push_inner_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
) -> DesignResult<Vec<RecordedShadow>> {
    let mut recorded = Vec::new();
    for (effect, drawn) in node.effects.iter().enumerate().filter(|(_, e)| e.visible) {
        if let EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } = drawn.kind
        {
            let command = ctx.builder.push_cmd(PaintCmd::InnerShadow {
                source,
                color,
                offset: [offset_x, offset_y],
                radius,
                spread: painted_spread(node, spread),
                blend_mode: drawn.blend_mode,
            })?;
            recorded.push(RecordedShadow { command, effect });
        }
    }
    Ok(recorded)
}
