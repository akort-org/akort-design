use std::f32::consts::TAU;

use tiny_skia::Transform;

use crate::error::DesignResult;
use crate::ir::{CornerRadii, EffectKind, NodeKind, NodeRecord, PaintKind, Transform2D};

use super::super::record_ctx::RecordContext;
use super::super::record_strokes::{PreparedNodeStrokes, emit_node_strokes};
use super::super::{EffectSource, PaintCmd, PathData, PathFillRule, PathId};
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
    /// Its children and strokes alone.
    Content,
}

pub(super) fn shadow_body(node: &NodeRecord, shape: &ShapePath) -> ShadowBody {
    if !is_container(node) {
        ShadowBody::Shape
    } else if !has_visible_fill(node) || !shape.exists() {
        ShadowBody::Content
    } else if node.clips_content {
        ShadowBody::Shape
    } else {
        ShadowBody::ShapeAndContent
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
    let path = ctx.builder.push_path(PathData::empty())?;
    Ok(Some(EffectSource::Path {
        path,
        fill_rule: PathFillRule::NonZero,
        transform,
    }))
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

fn is_frame(node: &NodeRecord) -> bool {
    matches!(
        node.kind,
        NodeKind::Frame
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Section
    )
}

fn is_container(node: &NodeRecord) -> bool {
    is_frame(node) || node.kind == NodeKind::Group
}

pub(super) fn is_unclipped_frame(node: &NodeRecord) -> bool {
    !node.clips_content && is_frame(node)
}

fn has_visible_fill(node: &NodeRecord) -> bool {
    node.fills.iter().any(|fill| {
        let clear = matches!(&fill.kind, PaintKind::Solid { color, .. } if color.a <= 0.0);
        fill.visible && fill.opacity > 0.0 && !clear
    })
}

/// Only a filled frame that clips spreads its shadow; layout bounds keep the full spread all the same.
pub(crate) fn painted_spread(node: &NodeRecord, spread: f32) -> f32 {
    let is_cast_by_content = is_container(node) && !has_visible_fill(node);
    if is_unclipped_frame(node) || is_cast_by_content {
        0.0
    } else {
        spread
    }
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

/// Gives a round shape that is grown by `outset` (or shrunk, if negative) the outline Figma draws:
/// each radius changes by the same amount and square corners stay square.
fn spread_source(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    [w, h]: [f32; 2],
    outset: f32,
) -> DesignResult<EffectSource> {
    let (EffectSource::Path {
        path,
        fill_rule,
        transform,
    }
    | EffectSource::RoundRect {
        path,
        fill_rule,
        transform,
        ..
    }) = source
    else {
        return Ok(source);
    };
    // False for NaN and infinity too, which the replays count as no spread.
    let has_outline = outset != 0.0 && outset.abs() <= MAX_SPREAD_OUTLINE;
    if !has_outline || !has_round_outline(node) {
        return Ok(source);
    }
    let radius = |r: f32| if r > 1e-4 { (r + outset).max(0.0) } else { 0.0 };
    let radii = node.corner_radii;
    let grown = NodeRecord {
        kind: node.kind,
        corner_radii: CornerRadii {
            top_left: radius(radii.top_left),
            top_right: radius(radii.top_right),
            bottom_right: radius(radii.bottom_right),
            bottom_left: radius(radii.bottom_left),
        },
        corner_smoothing: node.corner_smoothing,
        ..NodeRecord::default()
    };
    let outline = ctx
        .build_node_path_for_ctx(&grown, w + 2.0 * outset, h + 2.0 * outset)?
        .and_then(|path| path.transform(Transform::from_translate(-outset, -outset)));
    // Shrunk to nothing: eroding the shape itself leaves nothing either.
    let Some(outline) = outline else {
        return Ok(source);
    };
    Ok(EffectSource::SpreadPath {
        path,
        spread_path: ctx.push_skia_path(&outline)?,
        fill_rule,
        transform,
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

pub(in crate::raster::display_list) fn record_drop_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    size: [f32; 2],
) -> DesignResult<()> {
    record_drop_shadows_with_knockout(ctx, node, source, size, None, Transform2D::identity())?;
    Ok(())
}

pub(super) fn record_drop_shadows_with_knockout(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    size: [f32; 2],
    clip_knockout: Option<(PathId, PathFillRule)>,
    world_ts: Transform2D,
) -> DesignResult<Vec<usize>> {
    let mut emitted = Vec::new();
    for effect in node.effects.iter().filter(|e| e.visible) {
        if let EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node,
        } = effect.kind
        {
            let spread = painted_spread(node, spread);
            let source = spread_source(ctx, node, source, size, spread)?;
            // A clipping unfilled frame with `show_shadow_behind_node == false` knocks out its own clip box
            // so the shadow of its children does not bleed into transparent gaps inside the frame.
            let knockout = clip_knockout.filter(|_| !show_shadow_behind_node);
            if let Some((path, fill_rule)) = knockout {
                ctx.builder.push_cmd(PaintCmd::PushClip {
                    path,
                    fill_rule,
                    transform: world_ts,
                    inverted: true,
                })?;
            }
            emitted.push(ctx.builder.commands.len());
            ctx.builder.push_cmd(PaintCmd::DropShadow {
                source,
                color,
                offset: [offset_x, offset_y],
                radius,
                spread,
                show_behind_node: show_shadow_behind_node,
                blend_mode: effect.blend_mode,
            })?;
            if knockout.is_some() {
                ctx.builder.push_cmd(PaintCmd::PopClip)?;
            }
        }
    }
    Ok(emitted)
}

pub(in crate::raster::display_list) fn record_inner_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    size: [f32; 2],
) -> DesignResult<()> {
    for effect in node.effects.iter().filter(|e| e.visible) {
        if let EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } = effect.kind
        {
            let spread = painted_spread(node, spread);
            let source = spread_source(ctx, node, source, size, -spread)?;
            ctx.builder.push_cmd(PaintCmd::InnerShadow {
                source,
                color,
                offset: [offset_x, offset_y],
                radius,
                spread,
                blend_mode: effect.blend_mode,
            })?;
        }
    }
    Ok(())
}
