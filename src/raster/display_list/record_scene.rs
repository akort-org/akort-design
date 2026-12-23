use std::collections::BTreeSet;
use std::f32::consts::TAU;

use tiny_skia::{Path, Transform};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, CornerRadii, EffectKind, ImageScaleMode, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView, Transform2D,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::raster::geometry::scale_vector_path_for_node;
use crate::raster::transforms::{compute_crop_bounds_from_world_ts, subtree_has_unbounded_ink};
use crate::raster::{
    fill_rule_from_str, is_active_sibling_mask, resolve_fill_rule, resolve_occurrence_box,
};

use super::record_boolean::{record_boolean_expr, record_boolean_operation};
use super::record_ctx::RecordContext;
use super::record_icons::record_icon_node;
use super::record_pattern::try_record_pattern_fill;
use super::record_silhouette::record_silhouette;
use super::record_strokes::{PreparedNodeStrokes, emit_node_strokes, prepare_node_strokes};
use super::record_text::record_text_node;
use super::{
    BgBlurSpec, EffectSource, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint,
    inset_fill_path_for_opaque_inside_stroke,
};

/// A longer spread grows coverage by a square; its corners lie far outside of any canvas.
const MAX_SPREAD_OUTLINE: f32 = 10_000.0;

/// Diagnostics of the outline masks on groups, as code and message; the SVG export emits them too.
pub(crate) const EMPTY_OUTLINE_MASK: (&str, &str) = (
    "EmptyOutlineMask",
    "no layer in this mask group has an outline, so everything it masks is hidden",
);
pub(crate) const MISSING_MASK_OUTLINE: (&str, &str) = (
    "MissingMaskOutline",
    "this layer has no supported outline and is left out of its outline mask group",
);
pub(crate) const NESTED_OUTLINE_MASK: (&str, &str) = (
    "NestedOutlineMaskApproximated",
    "this mask inside an outline mask group adds its outline instead of masking its siblings",
);

#[derive(Debug, Clone, Copy)]
struct NodeFrame {
    world_ts: Transform2D,
    abs_origin: (f32, f32),
    w: f32,
    h: f32,
}

struct ShapePath {
    path: Option<Path>,
    fill_rule: PathFillRule,
    id: Option<PathId>,
}

impl ShapePath {
    fn build(ctx: &mut RecordContext<'_>, node: &NodeRecord, w: f32, h: f32) -> DesignResult<Self> {
        Ok(Self {
            path: ctx.build_node_path_for_ctx(node, w, h)?,
            fill_rule: PathFillRule::from_skia(resolve_fill_rule(node)),
            id: None,
        })
    }

    fn exists(&self) -> bool {
        self.path.is_some()
    }

    fn recorded(
        &mut self,
        ctx: &mut RecordContext<'_>,
    ) -> DesignResult<Option<(PathId, PathFillRule)>> {
        let Some(path) = &self.path else {
            return Ok(None);
        };
        let id = match self.id {
            Some(id) => id,
            None => {
                let id = ctx.push_skia_path(path)?;
                self.id = Some(id);
                id
            }
        };
        Ok(Some((id, self.fill_rule)))
    }

    fn effect_source(
        &mut self,
        ctx: &mut RecordContext<'_>,
        transform: Transform2D,
    ) -> DesignResult<Option<EffectSource>> {
        Ok(self
            .recorded(ctx)?
            .map(|(path, fill_rule)| EffectSource::Path {
                path,
                fill_rule,
                transform,
            }))
    }
}

pub(crate) fn record_node_subtree(
    ctx: &mut RecordContext<'_>,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    parent_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
    override_world_ts: Option<Transform2D>,
) -> DesignResult<()> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let Some(occ) = resolve_occurrence(doc, resolved, occ_id, source_id) else {
        return Ok(());
    };
    let node = occ.node.as_ref();
    if !node.visible || node.opacity <= 0.0 {
        return Ok(());
    }
    let (abs_x, abs_y, w, h) = resolve_occurrence_box(resolved, &occ.occ_id, node, parent_origin);
    let world_ts = ctx.resolve_occurrence_scene_transform(
        &occ.occ_id,
        node,
        parent_world_ts,
        parent_origin,
        override_world_ts,
        abs_x,
        abs_y,
        w,
        h,
    );
    let frame = NodeFrame {
        world_ts,
        abs_origin: (abs_x, abs_y),
        w,
        h,
    };
    let cull_bounds = if override_world_ts.is_none() {
        subtree_cull_bounds(doc, resolved, &occ)
    } else {
        None
    };
    let begin = ctx.builder.begin_subtree(cull_bounds)?;
    record_composited_node(ctx, &occ, frame)?;
    ctx.builder.end_subtree(begin)
}

pub(crate) fn record_children_with_masks(
    ctx: &mut RecordContext<'_>,
    ordered: &[(OccurrenceId, NodeId)],
    parent_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
) -> DesignResult<()> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let mut idx = 0;
    while let Some((child_occ, child_src)) = ordered.get(idx) {
        idx += 1;
        let Some(child) = resolve_occurrence(doc, resolved, child_occ, child_src) else {
            continue;
        };
        if !is_active_sibling_mask(&child.node) {
            record_node_subtree(
                ctx,
                child_occ,
                child_src,
                parent_world_ts,
                parent_origin,
                None,
            )?;
            continue;
        }

        let kind = child.node.mask_kind.unwrap_or(MaskKind::Alpha);
        if kind == MaskKind::Vector && child.node.kind == NodeKind::Group {
            // The union of several outlines is no single path, so it is drawn as an opaque alpha mask.
            ctx.builder.push_cmd(PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            })?;
            if !record_mask_outline(ctx, &child, parent_world_ts, parent_origin)? {
                let (code, message) = EMPTY_OUTLINE_MASK;
                ctx.emit_diag(code, child.node.id.as_str(), message.to_owned())?;
            }
        } else if kind == MaskKind::Vector {
            let mask = record_vector_mask(ctx, &child, parent_world_ts, parent_origin)?;
            ctx.builder.push_cmd(PaintCmd::PushMaskGroup {
                kind,
                vector_mask: Some(mask),
            })?;
        } else {
            ctx.builder.push_cmd(PaintCmd::PushMaskGroup {
                kind,
                vector_mask: None,
            })?;
            record_node_subtree(
                ctx,
                &child.occ_id,
                &child.source_id,
                parent_world_ts,
                parent_origin,
                None,
            )?;
        }
        ctx.builder.push_cmd(PaintCmd::BeginMaskContent)?;
        while let Some((next_occ, next_src)) = ordered.get(idx) {
            let next_is_mask = resolve_occurrence(doc, resolved, next_occ, next_src)
                .is_some_and(|o| is_active_sibling_mask(&o.node));
            if next_is_mask {
                break;
            }
            record_node_subtree(
                ctx,
                next_occ,
                next_src,
                parent_world_ts,
                parent_origin,
                None,
            )?;
            idx += 1;
        }
        ctx.builder.push_cmd(PaintCmd::PopMaskGroup)?;
    }
    Ok(())
}

fn mask_frame(
    ctx: &RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    parent_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
) -> NodeFrame {
    let node = occ.node.as_ref();
    let (x, y, w, h) = resolve_occurrence_box(ctx.resolved, &occ.occ_id, node, parent_origin);
    let world_ts = ctx.resolve_occurrence_scene_transform(
        &occ.occ_id,
        node,
        parent_world_ts,
        parent_origin,
        None,
        x,
        y,
        w,
        h,
    );
    NodeFrame {
        world_ts,
        abs_origin: (x, y),
        w,
        h,
    }
}

/// Fills the outline of the node, or those of all children of a group; false if there is none.
fn record_mask_outline(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    parent_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
) -> DesignResult<bool> {
    let node = occ.node.as_ref();
    let frame = mask_frame(ctx, occ, parent_world_ts, parent_origin);
    let NodeFrame { world_ts, w, h, .. } = frame;
    if node.kind == NodeKind::Group {
        let (doc, resolved) = (ctx.doc, ctx.resolved);
        let mut has_outline = false;
        for (child_occ, child_src) in &occ.children {
            let child = resolve_occurrence(doc, resolved, child_occ, child_src);
            let Some(child) = child.filter(|c| c.node.visible) else {
                continue;
            };
            if child.node.is_mask {
                let (code, message) = NESTED_OUTLINE_MASK;
                ctx.emit_diag(code, child.node.id.as_str(), message.to_owned())?;
            }
            has_outline |= record_mask_outline(ctx, &child, world_ts, Some(frame.abs_origin))?;
        }
        return Ok(has_outline);
    }
    let paint = ResolvedPaint::Solid(crate::ir::ColorRgba::new(1.0, 1.0, 1.0, 1.0));
    let (transform, node_size) = (world_ts, [w, h]);
    let (blend_mode, opacity) = (BlendMode::Normal, 1.0);
    let cmd = if node.kind == NodeKind::BooleanOperation {
        record_boolean_expr(ctx, node, &occ.children, world_ts, frame.abs_origin)?.map(|bool_id| {
            PaintCmd::FillBoolean {
                bool_id,
                transform,
                node_size,
                paint,
                blend_mode,
                opacity,
            }
        })
    } else {
        let outline = ShapePath::build(ctx, node, w, h)?.recorded(ctx)?;
        outline.map(|(path, fill_rule)| PaintCmd::FillPath {
            path,
            fill_rule,
            transform,
            node_size,
            paint,
            blend_mode,
            opacity,
        })
    };
    let Some(cmd) = cmd else {
        let (code, message) = MISSING_MASK_OUTLINE;
        ctx.emit_diag(code, node.id.as_str(), message.to_owned())?;
        return Ok(false);
    };
    ctx.builder.push_cmd(cmd)?;
    Ok(true)
}

fn record_vector_mask(
    ctx: &mut RecordContext<'_>,
    mask: &ResolvedOccurrence<'_>,
    parent_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
) -> DesignResult<(PathId, PathFillRule, Transform2D)> {
    let NodeFrame { world_ts, w, h, .. } = mask_frame(ctx, mask, parent_world_ts, parent_origin);
    let mut shape = ShapePath::build(ctx, mask.node.as_ref(), w, h)?;
    let (path, fill_rule) = match shape.recorded(ctx)? {
        Some(recorded) => recorded,
        // A mask without geometry has zero coverage, so the masked siblings stay hidden.
        None => (
            ctx.builder.push_path(PathData::empty())?,
            PathFillRule::NonZero,
        ),
    };
    Ok((path, fill_rule, world_ts))
}

fn subtree_cull_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
) -> Option<[f32; 4]> {
    let bx = resolved.layout.get(&occ.occ_id)?;
    let (x, y, w, h) = (bx.render_x, bx.render_y, bx.render_width, bx.render_height);
    if ![x, y, w, h].iter().all(|v| v.is_finite()) || (w <= 0.0 && h <= 0.0) {
        return None;
    }
    if subtree_has_unbounded_ink(doc, resolved, occ, &mut BTreeSet::new()) {
        return None;
    }
    Some([x, y, x + w, y + h])
}

fn pass_through_roi_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> Option<[f32; 4]> {
    if subtree_has_unbounded_ink(doc, resolved, occ, &mut BTreeSet::new()) {
        return None;
    }
    let (x, y, w, h) = compute_crop_bounds_from_world_ts(
        doc,
        resolved,
        occ,
        frame.world_ts,
        frame.abs_origin,
        frame.w,
        frame.h,
    );
    [x, y, w, h]
        .iter()
        .all(|v| v.is_finite())
        .then_some([x, y, x + w, y + h])
}

fn visible_background_blur_radii(node: &NodeRecord) -> impl Iterator<Item = f32> + '_ {
    node.effects
        .iter()
        .filter(|e| e.visible)
        .filter_map(|e| match e.kind {
            EffectKind::BackgroundBlur { radius } if radius.is_finite() && radius > 0.0 => {
                Some(radius)
            }
            _ => None,
        })
}

fn collect_background_blurs(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    shape: &mut ShapePath,
    transform: Transform2D,
) -> DesignResult<Vec<BgBlurSpec>> {
    if visible_background_blur_radii(node).next().is_none() {
        return Ok(Vec::new());
    }
    let Some((path, fill_rule)) = shape.recorded(ctx)? else {
        return Ok(Vec::new());
    };
    Ok(visible_background_blur_radii(node)
        .map(|radius| BgBlurSpec {
            path,
            fill_rule,
            transform,
            radius,
        })
        .collect())
}

fn record_composited_node(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> DesignResult<()> {
    let node = occ.node.as_ref();
    let layer_blur_radius = node
        .effects
        .iter()
        .filter(|e| e.visible)
        .find_map(|e| match e.kind {
            EffectKind::LayerBlur { radius } if radius.is_finite() && radius > 0.0 => Some(radius),
            _ => None,
        });
    for effect in &node.effects {
        if effect.visible
            && let EffectKind::Exotic { kind, .. } = &effect.kind
        {
            ctx.emit_diag(
                "UnsupportedEffectDiagnostic",
                node.id.as_str(),
                format!("unsupported exotic effect `{kind}` skipped during rasterization"),
            )?;
        }
    }

    let mut shape = ShapePath::build(ctx, node, frame.w, frame.h)?;
    let bg_blurs = collect_background_blurs(ctx, node, &mut shape, frame.world_ts)?;
    let has_layer_compositing = layer_blur_radius.is_some() || (node.opacity - 1.0).abs() > 1e-4;
    let opacity = node.opacity.clamp(0.0, 1.0);

    if node.blend_mode == BlendMode::PassThrough && has_layer_compositing {
        // Children are stored in page space; `move_page_bounds` moves the result to the scene.
        let mut on_page = frame;
        on_page.world_ts = ctx.to_page_space(frame.world_ts);
        let roi_scene_bounds = pass_through_roi_bounds(ctx.doc, ctx.resolved, occ, on_page);
        ctx.builder.push_cmd(PaintCmd::PushPassThroughLayer {
            opacity,
            layer_blur_radius,
            max_bg_blur_radius: visible_background_blur_radii(node).fold(0.0, f32::max),
            roi_scene_bounds,
        })?;
        record_background_blurs(ctx, bg_blurs)?;
        record_node_content(ctx, occ, frame, shape)?;
        ctx.builder.push_cmd(PaintCmd::PopPassThroughLayer)?;
        return Ok(());
    }

    let needs_isolation = has_layer_compositing
        || match node.blend_mode {
            BlendMode::PassThrough => false,
            BlendMode::Normal => !occ.children.is_empty(),
            _ => true,
        };
    if !needs_isolation {
        record_background_blurs(ctx, bg_blurs)?;
        return record_node_content(ctx, occ, frame, shape);
    }

    ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity,
        blend_mode: node.blend_mode,
        layer_blur_radius,
        bg_blurs,
        bounds_hint: None,
    })?;
    record_node_content(ctx, occ, frame, shape)?;
    ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
    Ok(())
}

fn record_background_blurs(
    ctx: &mut RecordContext<'_>,
    bg_blurs: Vec<BgBlurSpec>,
) -> DesignResult<()> {
    for spec in bg_blurs {
        ctx.builder
            .push_cmd(PaintCmd::BackgroundBlur { spec, opacity: 1.0 })?;
    }
    Ok(())
}

fn record_node_content(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
    mut shape: ShapePath,
) -> DesignResult<()> {
    let node = occ.node.as_ref();
    let NodeFrame { world_ts, w, h, .. } = frame;
    if node.kind == NodeKind::BooleanOperation {
        return record_boolean_operation(
            ctx,
            node,
            &occ.children,
            world_ts,
            frame.abs_origin,
            w,
            h,
        );
    }

    let size = [w, h];
    let body = shadow_body(node, &shape);
    // Shadows of the content are recorded before it, so they name their source only afterwards.
    let mut unsourced: Vec<usize> = Vec::new();
    let mut content_start = ctx.builder.commands.len();
    if has_visible_effect(node, |k| matches!(k, EffectKind::DropShadow { .. }))
        && let Some(source) = shadow_source(ctx, body, &mut shape, world_ts)?
    {
        let clip_knockout = if body == ShadowBody::Content && node.clips_content {
            shape.recorded(ctx)?
        } else {
            None
        };
        let shadow_cmds =
            record_drop_shadows_with_knockout(ctx, node, source, size, clip_knockout, world_ts)?;
        if body != ShadowBody::Shape {
            unsourced.extend(shadow_cmds);
        }
    }

    let mut pending_strokes = None;
    let mut has_shape_body = false;
    match node.kind {
        NodeKind::Text | NodeKind::TextPath => {
            ctx.collect_node_paint_diagnostics(node, true, true)?;
            record_text_node(ctx, &occ.occ_id, &occ.source_id, node, w, h, world_ts)?;
        }
        NodeKind::Icon => {
            ctx.collect_node_paint_diagnostics(node, true, true)?;
            record_icon_node(ctx, node, w, h, world_ts)?;
        }
        _ => {
            let prepared = prepare_node_strokes(ctx, node, &occ.occ_id, &occ.source_id, w, h)?;
            if shape.exists() {
                record_shape_fills(ctx, node, frame, &mut shape)?;
                has_shape_body = true;
                pending_strokes = Some(prepared);
            } else if prepared.has_geometry() {
                ctx.collect_node_paint_diagnostics(node, true, false)?;
                pending_strokes = Some(prepared);
            } else {
                ctx.collect_node_paint_diagnostics(node, true, true)?;
            }
        }
    }

    if is_unclipped_frame(node) {
        record_node_strokes(ctx, node, frame, &mut shape, pending_strokes.take())?;
    }
    if body == ShadowBody::ShapeAndContent {
        content_start = ctx.builder.commands.len();
    }
    record_node_children(ctx, occ, frame, &mut shape)?;
    if (has_shape_body || body == ShadowBody::Content)
        && has_visible_effect(node, |k| matches!(k, EffectKind::InnerShadow { .. }))
        && let Some(source) = shadow_source(ctx, body, &mut shape, world_ts)?
    {
        let first = ctx.builder.commands.len();
        record_inner_shadows(ctx, node, source, size)?;
        if body != ShadowBody::Shape {
            unsourced.extend(first..ctx.builder.commands.len());
        }
    }
    record_node_strokes(ctx, node, frame, &mut shape, pending_strokes)?;
    if unsourced.is_empty() {
        return Ok(());
    }
    let own_shape = match body {
        ShadowBody::ShapeAndContent => shape.effect_source(ctx, world_ts)?,
        ShadowBody::Shape | ShadowBody::Content => None,
    };
    let content = content_start..ctx.builder.commands.len();
    if let Some(source) = record_silhouette(ctx, node, own_shape, content)? {
        for idx in unsourced {
            ctx.builder.set_shadow_source(idx, source)?;
        }
    }
    Ok(())
}

/// What the shadows of a node are cast by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShadowBody {
    /// Its geometry; nothing sticks out of it.
    Shape,
    /// Its geometry and whatever its children show beyond it.
    ShapeAndContent,
    /// Its children and strokes alone.
    Content,
}

fn shadow_body(node: &NodeRecord, shape: &ShapePath) -> ShadowBody {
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
fn shadow_source(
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

fn record_node_strokes(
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

fn is_unclipped_frame(node: &NodeRecord) -> bool {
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
    let EffectSource::Path {
        path,
        fill_rule,
        transform,
    } = source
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

fn record_node_children(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
    shape: &mut ShapePath,
) -> DesignResult<()> {
    if occ.children.is_empty() {
        return Ok(());
    }
    let node = occ.node.as_ref();
    if node.clips_content {
        // Clipping to a node without geometry (zero size) hides every child.
        let Some((path, fill_rule)) = shape.recorded(ctx)? else {
            return Ok(());
        };
        ctx.builder.push_cmd(PaintCmd::PushClip {
            path,
            fill_rule,
            transform: frame.world_ts,
            inverted: false,
        })?;
    }
    let origin = Some(frame.abs_origin);
    if node
        .auto_layout
        .as_ref()
        .is_some_and(|al| al.reverse_z_index)
    {
        let mut ordered = occ.children.clone();
        ordered.reverse();
        record_children_with_masks(ctx, &ordered, frame.world_ts, origin)?;
    } else {
        record_children_with_masks(ctx, &occ.children, frame.world_ts, origin)?;
    }
    if node.clips_content {
        ctx.builder.push_cmd(PaintCmd::PopClip)?;
    }
    Ok(())
}

fn record_shape_fills(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
    shape: &mut ShapePath,
) -> DesignResult<()> {
    let size = [frame.w, frame.h];
    if node.fills.iter().any(|f| f.visible && f.opacity > 0.0) {
        let targets = record_fill_targets(ctx, node, frame, shape)?;
        if !targets.is_empty() {
            for fill in &node.fills {
                record_path_fill(ctx, node, fill, &targets, frame.world_ts, size)?;
            }
        }
    }
    if node.kind != NodeKind::Image || !node.fills.is_empty() {
        return Ok(());
    }
    let Some(asset_hash) = &node.image_asset else {
        return ctx.emit_diag(
            "MissingImageAsset",
            node.id.as_str(),
            "image node has no fills or image_asset".to_owned(),
        );
    };
    let synthetic = Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: asset_hash.clone(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
        },
    };
    if let Some(target) = shape.recorded(ctx)? {
        record_path_fill(ctx, node, &synthetic, &[target], frame.world_ts, size)?;
    }
    Ok(())
}

fn record_fill_targets(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
    shape: &mut ShapePath,
) -> DesignResult<Vec<(PathId, PathFillRule)>> {
    let NodeFrame { w, h, .. } = frame;
    if node.kind == NodeKind::Vector
        && let Some(vector) = node.vector.as_ref()
        && !vector.path_winding_rules.is_empty()
        && vector.path_winding_rules.len() == vector.path_commands.len()
    {
        let mut targets = Vec::with_capacity(vector.path_commands.len());
        for (cmd, rule) in vector.path_commands.iter().zip(&vector.path_winding_rules) {
            if let Some(path) = ctx
                .build_vector_path_for_node(std::slice::from_ref(cmd), node.id.as_str())?
                .and_then(|p| scale_vector_path_for_node(node, p, w, h))
            {
                let rule = PathFillRule::from_skia(fill_rule_from_str(rule));
                targets.push((ctx.push_skia_path(&path)?, rule));
            }
        }
        return Ok(targets);
    }
    if let Some(inset) = inset_fill_path_for_opaque_inside_stroke(node, w, h) {
        return Ok(vec![(ctx.push_skia_path(&inset)?, shape.fill_rule)]);
    }
    Ok(shape.recorded(ctx)?.into_iter().collect())
}

pub(super) fn record_path_fill(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    fill: &Paint,
    targets: &[(PathId, PathFillRule)],
    transform: Transform2D,
    node_size: [f32; 2],
) -> DesignResult<()> {
    if try_record_pattern_fill(ctx, node, fill, targets, transform, node_size)? {
        return Ok(());
    }
    let Some(resolved) = ctx.resolve_paint(fill, node.id.as_str())? else {
        return Ok(());
    };
    for &(path, fill_rule) in targets {
        ctx.builder.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule,
            transform,
            node_size,
            paint: resolved.paint.clone(),
            blend_mode: resolved.blend_mode,
            opacity: resolved.opacity,
        })?;
    }
    Ok(())
}

fn has_visible_effect(node: &NodeRecord, matches_kind: impl Fn(&EffectKind) -> bool) -> bool {
    node.effects
        .iter()
        .any(|e| e.visible && matches_kind(&e.kind))
}

pub(super) fn record_drop_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    size: [f32; 2],
) -> DesignResult<()> {
    record_drop_shadows_with_knockout(ctx, node, source, size, None, Transform2D::identity())?;
    Ok(())
}

fn record_drop_shadows_with_knockout(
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

pub(super) fn record_inner_shadows(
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

#[cfg(test)]
mod tests;
