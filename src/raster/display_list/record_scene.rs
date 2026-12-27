use std::borrow::Cow;
use std::collections::BTreeSet;

use tiny_skia::Path;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, EffectKind, ImageScaleMode, MaskKind, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Paint, PaintKind, ProgressiveBlur, ResolvedView, Transform2D,
    exotic_effect_name,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::raster::geometry::scale_vector_path_for_node;
use crate::raster::raster_shadow::is_exact_radius;
use crate::raster::transforms::{compute_drawn_bounds, subtree_has_unbounded_ink};
use crate::raster::{
    covers_masked_siblings, fill_rule_from_str, is_active_sibling_mask, resolve_fill_rule,
    resolve_occurrence_box,
};

use super::record_boolean::{record_boolean_expr, record_boolean_operation};
use super::record_ctx::RecordContext;
use super::record_fills::{is_plain, push_fills, record_path_fills};
use super::record_icons::record_icon_node;
use super::record_pattern::try_record_pattern_fill;
use super::record_silhouette::{SilhouetteUse, record_silhouette};
use super::record_strokes::{all_subpaths_closed, prepare_node_strokes};
use super::record_text::{record_text_node, text_outline};
use super::{
    EffectSource, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint, RoundedOutline,
    inset_fill_path_for_opaque_inside_stroke,
};

mod blurred_group;
mod child_boxes;
mod clip_reach;
mod closed_form;
mod cutouts;
mod glass;
mod isolation;
mod masks;
mod progressive;
mod shadows;
mod underlay;
mod undrawn;

use blurred_group::{BlurredGroup, close_blurred_group};
pub(super) use child_boxes::is_rect;
use child_boxes::{least_gap, shows_children};
use clip_reach::cuts_content;
pub(super) use closed_form::blurred_rect_outline;
use closed_form::{
    Content, blurred_child, blurred_rect, lone_child_shape, lone_shape, visible_strokes,
};
use cutouts::{Cutout, child_cutouts};
use glass::{
    collect_background_blurs, collect_glass_effects, mark_in_round_clip, record_glass_effects,
    settle_content_blurs,
};
use isolation::{fade_single_draw, isolates_node, isolates_round_clip, may_draw_once, plain_layer};
pub(crate) use masks::{drawn_mask, effective_mask_kind, is_blank_mask};
use shadows::{
    PaintedCaster, ShadowBody, blends_shadows, empty_source, has_visible_effect, has_visible_fill,
    is_container, is_unclipped_frame, mark_layered, painted_caster, push_drop_shadows,
    push_inner_shadows, record_node_strokes, report_gaussian, report_inner_shadows_of_lines,
    settle_lone_shadows, settle_shadows, settle_shadows_in_strokes, settle_stroked_shadows,
    shadow_body, shadow_source, stroked_cutout,
};
pub(crate) use shadows::{has_round_outline, painted_spread};
pub(super) use shadows::{record_drop_shadows, record_inner_shadows};
pub(super) use underlay::record_underlay;
use undrawn::report_undrawn;
pub(crate) use undrawn::{undrawn_stroke_look, undrawn_strokes};

/// Reported by the SVG export, which cuts with the outline alone.
pub(crate) const STROKED_MASK_IGNORED: (&str, &str) = (
    "VectorMaskStrokeIgnored",
    "this vector mask also cuts with its strokes, shadows and blur, which the SVG leaves out",
);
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
    rounded: Option<RoundedOutline>,
    fill_rule: PathFillRule,
    id: Option<PathId>,
}

impl ShapePath {
    fn build(ctx: &mut RecordContext<'_>, node: &NodeRecord, w: f32, h: f32) -> DesignResult<Self> {
        Ok(Self {
            path: ctx.build_node_path_for_ctx(node, w, h)?,
            rounded: RoundedOutline::of(node, w, h).map(|outline| RoundedOutline {
                is_stroked: visible_strokes(node).next().is_some(),
                ..outline
            }),
            fill_rule: PathFillRule::from_skia(resolve_fill_rule(node)),
            id: None,
        })
    }

    fn exists(&self) -> bool {
        self.path.is_some()
    }

    fn is_closed(&self) -> bool {
        self.path.as_ref().is_some_and(all_subpaths_closed)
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
                let path = PathData::from_tiny_skia_path(path);
                let id = ctx.builder.push_rounded_path(path, self.rounded)?;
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
    report_limits(ctx, &occ)?;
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

        report_limits(ctx, &child)?;
        let kind = effective_mask_kind(&child.node, || {
            let parent_ts = Some(ctx.to_page_space(parent_world_ts));
            covers_masked_siblings(doc, resolved, &ordered[idx - 1..], parent_ts, parent_origin)
        });
        if kind == MaskKind::Vector && !child.node.kind.has_single_outline() {
            // These outlines are no single path, so they are drawn as an opaque alpha mask.
            ctx.builder.push_cmd(PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            })?;
            if !record_mask_outline(ctx, &child, parent_world_ts, parent_origin)? {
                let (code, message) = EMPTY_OUTLINE_MASK;
                ctx.emit_diag(code, child.node.id.as_str(), message.to_owned())?;
            }
        } else if kind == MaskKind::Vector
            && let Some(node) = drawn_mask(&child.node)
        {
            ctx.builder.push_cmd(PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            })?;
            let frame = mask_frame(ctx, &child, parent_world_ts, parent_origin);
            record_composited_node(ctx, &alone(&child, node), frame)?;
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

pub(super) fn report_limits(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
) -> DesignResult<()> {
    let limited = occ.limit_diagnostic();
    limited.map_or(Ok(()), |found| ctx.push_diagnostic_dedup(found))
}

/// `node` in place of the one of `occ`, without its children.
fn alone(occ: &ResolvedOccurrence<'_>, node: NodeRecord) -> ResolvedOccurrence<'static> {
    ResolvedOccurrence {
        occ_id: occ.occ_id.clone(),
        source_id: occ.source_id.clone(),
        node: Cow::Owned(node),
        children: Vec::new(),
        is_limited: occ.is_limited,
    }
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
pub(super) fn record_mask_outline(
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
        let outline = if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
            if let Some(node) = drawn_mask(node) {
                record_composited_node(ctx, &alone(occ, node), frame)?;
                return Ok(true);
            }
            let outline = text_outline(ctx, (&occ.occ_id, &occ.source_id), node, (w, h))?;
            let path = outline.map(|path| ctx.push_skia_path(&path)).transpose()?;
            path.map(|path| (path, PathFillRule::NonZero))
        } else {
            ShapePath::build(ctx, node, w, h)?.recorded(ctx)?
        };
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
        Some(recorded) if !is_blank_mask(&mask.node, !mask.children.is_empty()) => recorded,
        // A mask without geometry has zero coverage, so the masked siblings stay hidden.
        _ => (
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
    ctx: &RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> Option<[f32; 4]> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    if subtree_has_unbounded_ink(doc, resolved, occ, &mut BTreeSet::new()) {
        return None;
    }
    let (x, y, w, h) = compute_drawn_bounds(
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

fn record_composited_node(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> DesignResult<()> {
    let start = ctx.builder.commands.len();
    record_layers_and_content(ctx, occ, frame)?;
    settle_content_blurs(ctx, (occ.node.as_ref(), frame), start)
}

fn record_layers_and_content(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> DesignResult<()> {
    let node = occ.node.as_ref();
    let layer_blur = progressive::find_layer_blur(node, frame);
    let layer_blur_radius = layer_blur.map(|(_, radius, _)| radius);
    let layer_blur_progressive = layer_blur.and_then(|(_, _, prog)| prog);
    if layer_blur_progressive.is_some() {
        progressive::report_unproven_progressive(ctx, node, frame, false)?;
    }
    for effect in &node.effects {
        if effect.visible
            && let EffectKind::Exotic { kind, raw } = &effect.kind
            && kind != "GLASS"
            && ProgressiveBlur::of(&effect.kind).is_none()
        {
            ctx.emit_diag(
                "UnsupportedEffectDiagnostic",
                node.id.as_str(),
                format!(
                    "unsupported {} skipped during rasterization",
                    exotic_effect_name(kind, raw)
                ),
            )?;
        }
    }

    report_undrawn(ctx, node)?;

    let mut shape = ShapePath::build(ctx, node, frame.w, frame.h)?;
    let (mut bg_blurs, mut bg_progs) = collect_background_blurs(ctx, node, &mut shape, frame)?;
    let glasses = collect_glass_effects(ctx, node, &mut shape, frame)?;
    let has_layer_compositing = layer_blur_radius.is_some() || (node.opacity - 1.0).abs() > 1e-4;
    let opacity = node.opacity.clamp(0.0, 1.0);
    // Children are stored in page space; `move_page_bounds` moves the bounds of a layer to the scene.
    let mut on_page = frame;
    on_page.world_ts = ctx.to_page_space(frame.world_ts);

    if let Some((effect, radius, None)) = layer_blur {
        let content = shown_content(ctx, occ, frame, true);
        let blurred = match blurred_rect(ctx, node, frame, &mut shape, content, radius)? {
            None => blurred_child(ctx, occ, frame, radius)?,
            blurred => blurred,
        };
        if let Some(blurred) = blurred {
            // The node has no other effect.
            debug_assert!(bg_blurs.is_empty());
            let (open, close) = if node.blend_mode == BlendMode::PassThrough {
                let open = PaintCmd::PushPassThroughLayer {
                    opacity,
                    roi_scene_bounds: pass_through_roi_bounds(ctx, occ, on_page),
                };
                (open, PaintCmd::PopPassThroughLayer)
            } else {
                let open = PaintCmd::PushIsolatedLayer {
                    opacity,
                    blend_mode: node.blend_mode,
                    layer_blur_radius: None,
                    bg_blurs,
                    bounds_hint: None,
                };
                (open, PaintCmd::PopIsolatedLayer)
            };
            ctx.builder.push_cmd(open)?;
            ctx.builder.push_cmd(blurred)?;
            ctx.builder.push_cmd(close)?;
            return Ok(());
        }
        if node.blend_mode != BlendMode::PassThrough && !is_exact_radius(radius) {
            report_gaussian(ctx, node, effect)?;
        }
    }

    if !has_layer_compositing && !isolates_node(occ) {
        progressive::record_bg_blurs(ctx, bg_blurs, bg_progs)?;
        record_glass_effects(ctx, glasses)?;
        return record_node_content(ctx, occ, frame, shape);
    }
    let mut layer_bg_progs = Vec::new();
    let (open, close) = if node.blend_mode == BlendMode::PassThrough {
        let roi_scene_bounds = pass_through_roi_bounds(ctx, occ, on_page);
        if let Some((effect, radius, progressive)) = layer_blur {
            let layer = BlurredGroup {
                opacity,
                radius,
                progressive,
                bg_blurs,
                bg_blur_progs: bg_progs,
                page_bounds: roi_scene_bounds,
                page_shift: [
                    on_page.world_ts.m02 - frame.world_ts.m02,
                    on_page.world_ts.m12 - frame.world_ts.m12,
                ],
            };
            let start = layer.open(ctx)?;
            record_glass_effects(ctx, glasses)?;
            record_node_content(ctx, occ, frame, shape)?;
            close_blurred_group(ctx, node, (start, effect))?;
            if progressive.is_none() && !is_exact_radius(radius) {
                report_gaussian(ctx, node, effect)?;
            }
            return Ok(());
        }
        let open = PaintCmd::PushPassThroughLayer {
            opacity,
            roi_scene_bounds,
        };
        (open, PaintCmd::PopPassThroughLayer)
    } else {
        // With a mode the blur is part of the layer, which blends with the canvas as it is. Open: no golden shows that under a layer blur.
        let stays_below = is_plain(node.blend_mode) || layer_blur_radius.is_some();
        let layer_blurs = if stays_below {
            layer_bg_progs = std::mem::take(&mut bg_progs);
            std::mem::take(&mut bg_blurs)
        } else {
            Vec::new()
        };
        let open = PaintCmd::PushIsolatedLayer {
            opacity,
            blend_mode: node.blend_mode,
            layer_blur_radius,
            bg_blurs: layer_blurs,
            bounds_hint: None,
        };
        (open, PaintCmd::PopIsolatedLayer)
    };
    if may_draw_once(occ) && layer_blur_progressive.is_none() && layer_bg_progs.is_empty() {
        let start = ctx.builder.commands.len();
        record_node_content(ctx, occ, frame, shape)?;
        if fade_single_draw(&mut ctx.builder, start, opacity, node.blend_mode) {
            return Ok(());
        }
        return ctx.builder.enclose_commands(start, open, close);
    }
    let open_idx = ctx.builder.push_cmd(open)?;
    if let Some(prog) = layer_blur_progressive {
        ctx.builder.mark_progressive_layer_blur(open_idx, prog)?;
    }
    progressive::mark_layer_bg_blurs(ctx, open_idx, &layer_bg_progs)?;
    progressive::record_bg_blurs(ctx, bg_blurs, bg_progs)?;
    record_glass_effects(ctx, glasses)?;
    record_node_content(ctx, occ, frame, shape)?;
    ctx.builder.push_cmd(close)?;
    Ok(())
}

/// `is_within`: does everything that the children show lie within the outline of their parent?
fn shown_content(
    ctx: &RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
    is_within: bool,
) -> Content {
    if !shows_children(ctx, occ) {
        Content::NoneShown
    } else if is_within {
        Content::WithinOutline(least_gap(ctx, occ, frame))
    } else {
        Content::BeyondOutline
    }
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
    let caster = painted_caster(node, &shape);
    // Shadows are recorded before what may cast them, so they name their source only at the end.
    let mut shadows = Vec::new();
    if has_visible_effect(node, |k| matches!(k, EffectKind::DropShadow { .. }))
        && let Some(source) = shadow_source(ctx, body, &mut shape, world_ts)?
    {
        let clip_knockout = match caster {
            Some(caster) => stroked_cutout(ctx, node, &mut shape, caster, size)?,
            None if body == ShadowBody::Content && node.clips_content => shape.recorded(ctx)?,
            None => None,
        };
        let own = clip_knockout.map(|(path, fill_rule)| Cutout {
            path,
            fill_rule,
            transform: world_ts,
        });
        let mut cutouts = child_cutouts(ctx, occ, frame, body, &mut shape)?;
        cutouts.extend(own);
        let blends = !node.clips_content && !occ.children.is_empty() && blends_shadows(node);
        if blends {
            ctx.builder.push_cmd(plain_layer())?;
        }
        shadows = push_drop_shadows(ctx, node, source, &cutouts)?;
        if blends {
            ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
        }
    }
    let drop_shadows = shadows.len();

    let layer_start = ctx.builder.commands.len();
    let mut content_start = layer_start;
    let mut pending_strokes = None;
    let mut has_shape_body = false;
    match node.kind {
        NodeKind::Text | NodeKind::TextPath => {
            ctx.collect_node_paint_diagnostics(node, true, false)?;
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
    let children_start = ctx.builder.commands.len();
    record_node_children(ctx, occ, frame, &mut shape)?;
    if node.clips_content
        && has_round_outline(node)
        && let Some((path, fill_rule)) = shape.recorded(ctx)?
        // A fill of its own lies in the corners; the first command after it is the clip.
        && (has_visible_fill(node)
            || cuts_content(
                &ctx.builder,
                (path, fill_rule, world_ts),
                children_start + 1,
                &ctx.budget,
            )?)
    {
        mark_in_round_clip(ctx, children_start);
        if isolates_round_clip(ctx, occ) {
            ctx.builder
                .enclose_commands(layer_start, plain_layer(), PaintCmd::PopIsolatedLayer)?;
        }
    }
    let has_inner = (has_shape_body || body == ShadowBody::Content)
        && has_visible_effect(node, |k| matches!(k, EffectKind::InnerShadow { .. }));
    let inner_source = if has_inner {
        shadow_source(ctx, body, &mut shape, world_ts)?
    } else {
        report_inner_shadows_of_lines(ctx, node, pending_strokes.is_some())?;
        None
    };
    // Without a fill it falls into the strokes and thus lies on them.
    let falls_into_strokes = matches!(caster, Some(PaintedCaster::Strokes(_)));
    if let Some(source) = inner_source.filter(|_| !falls_into_strokes) {
        shadows.extend(push_inner_shadows(ctx, node, source)?);
    }
    let strokes_start = ctx.builder.commands.len();
    record_node_strokes(ctx, node, frame, &mut shape, pending_strokes)?;
    let strokes = strokes_start..ctx.builder.commands.len();
    if let Some(source) = inner_source.filter(|_| falls_into_strokes) {
        shadows.extend(push_inner_shadows(ctx, node, source)?);
    }
    if shadows.is_empty() {
        return Ok(());
    }
    let own_shape = match body {
        ShadowBody::Shape | ShadowBody::ShapeAndContent => shape.effect_source(ctx, world_ts)?,
        ShadowBody::Content => None,
    };
    if let Some(caster) = caster
        && (drop_shadows > 0 || falls_into_strokes)
    {
        let fill = match caster {
            PaintedCaster::ShapeAndStrokes(_) => own_shape,
            PaintedCaster::Strokes(_) => None,
        };
        let source =
            match record_silhouette(ctx, node, fill, strokes.clone(), SilhouetteUse::Shadow)? {
                Some(source) => source,
                None => empty_source(ctx, world_ts)?,
            };
        let fills = usize::from(fill.is_some());
        mark_layered(ctx, strokes, fills, &shadows[..drop_shadows]);
        let inner = shadows.split_off(drop_shadows);
        settle_stroked_shadows(ctx, node, caster, source, (size, world_ts), &shadows)?;
        if falls_into_strokes {
            return settle_shadows_in_strokes(ctx, node, source, &inner);
        }
        shadows = inner;
    }
    let (source, content) = if body == ShadowBody::Shape {
        (own_shape, Content::NoneShown)
    } else {
        let content = content_start..ctx.builder.commands.len();
        let source =
            record_silhouette(ctx, node, own_shape, content.clone(), SilhouetteUse::Shadow)?;
        if let (None, Some(found)) = (own_shape, source)
            && is_container(node)
            // Open: no golden shows a frame that clips.
            && !node.clips_content
        {
            let lone = match lone_shape(&ctx.builder, found, content.clone()) {
                Some(lone) => Some(lone),
                None => lone_child_shape(ctx, occ, frame)?,
            };
            if let Some(lone) = lone {
                let inner = shadows.split_off(drop_shadows.min(shadows.len()));
                settle_lone_shadows(ctx, node, lone, &shadows)?;
                shadows = inner;
            }
        }
        if is_container(node) {
            // The strokes of an unclipped frame lie before its content.
            let strokes = visible_strokes(node).filter(|_| is_unclipped_frame(node));
            let others = usize::from(own_shape.is_some()) + strokes.count();
            mark_layered(ctx, content, others, &shadows);
        }
        let shown = shown_content(ctx, occ, frame, source == own_shape);
        (source, shown)
    };
    let source = match source {
        Some(source) => source,
        None => empty_source(ctx, world_ts)?,
    };
    settle_shadows(ctx, node, source, size, content, &shadows)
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
    progressive::with_clip_scope(ctx, node, frame.world_ts, |ctx| {
        if node
            .auto_layout
            .as_ref()
            .is_some_and(|al| al.reverse_z_index)
        {
            let mut ordered = occ.children.clone();
            ordered.reverse();
            record_children_with_masks(ctx, &ordered, frame.world_ts, origin)
        } else {
            record_children_with_masks(ctx, &occ.children, frame.world_ts, origin)
        }
    })?;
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
            record_path_fills(ctx, node, &targets, frame.world_ts, size)?;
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
            rotation: 0.0,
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
    let is_shape = matches!(node.kind, NodeKind::Rectangle | NodeKind::RoundedRectangle);
    let fill = |rounded: RoundedOutline| rounded.of_fill(is_shape && rounded.is_stroked);
    let rounded = shape.rounded.map(fill);
    // Figma fills the whole outline and draws an opaque stroke over it.
    let inset = inset_fill_path_for_opaque_inside_stroke(node, w, h);
    let own = shape.path.as_ref().filter(|_| rounded != shape.rounded);
    if let Some(path) = inset.as_ref().or(own) {
        let path = PathData::from_tiny_skia_path(path);
        let path = ctx.builder.push_rounded_path(path, rounded)?;
        return Ok(vec![(path, shape.fill_rule)]);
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
    // Round corners filled with a picture are cubic, but those of frames stay circles. Ellipses are not measured.
    let is_shape = matches!(node.kind, NodeKind::Rectangle | NodeKind::RoundedRectangle);
    if !is_shape || !matches!(resolved.paint, ResolvedPaint::Image { .. }) {
        return push_fills(ctx, &resolved, targets, transform, node_size);
    }
    let mut targets = targets.to_vec();
    for (path, _) in &mut targets {
        *path = ctx.builder.with_cubic_corners(*path)?;
    }
    push_fills(ctx, &resolved, &targets, transform, node_size)
}

#[cfg(test)]
mod closed_form_fit_tests;
#[cfg(test)]
mod closed_form_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod underlay_tests;
