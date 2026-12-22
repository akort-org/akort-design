use std::collections::BTreeSet;

use tiny_skia::Path;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, EffectKind, ImageScaleMode, MaskKind, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView, Transform2D,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::raster::geometry::scale_vector_path_for_node;
use crate::raster::transforms::{compute_crop_bounds_from_world_ts, subtree_has_unbounded_ink};
use crate::raster::{
    fill_rule_from_str, is_active_sibling_mask, resolve_fill_rule, resolve_occurrence_box,
};

use super::record_boolean::record_boolean_operation;
use super::record_ctx::RecordContext;
use super::record_icons::record_icon_node;
use super::record_strokes::{emit_node_strokes, prepare_node_strokes};
use super::record_text::record_text_node;
use super::{
    BgBlurSpec, EffectSource, PaintCmd, PathData, PathFillRule, PathId,
    inset_fill_path_for_opaque_inside_stroke,
};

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
        if kind == MaskKind::Vector {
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

fn record_vector_mask(
    ctx: &mut RecordContext<'_>,
    mask: &ResolvedOccurrence<'_>,
    parent_world_ts: Transform2D,
    parent_origin: Option<(f32, f32)>,
) -> DesignResult<(PathId, PathFillRule, Transform2D)> {
    let node = mask.node.as_ref();
    let (x, y, w, h) = resolve_occurrence_box(ctx.resolved, &mask.occ_id, node, parent_origin);
    let world_ts = ctx.resolve_occurrence_scene_transform(
        &mask.occ_id,
        node,
        parent_world_ts,
        parent_origin,
        None,
        x,
        y,
        w,
        h,
    );
    let mut shape = ShapePath::build(ctx, node, w, h)?;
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
        let roi_scene_bounds = pass_through_roi_bounds(ctx.doc, ctx.resolved, occ, frame);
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

    if has_visible_effect(node, |k| matches!(k, EffectKind::DropShadow { .. }))
        && let Some(source) = shape.effect_source(ctx, world_ts)?
    {
        record_drop_shadows(ctx, node, source)?;
    }

    let mut deferred_strokes = None;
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
            let prepared = prepare_node_strokes(ctx, node, &occ.source_id, w, h)?;
            if shape.exists() {
                record_shape_fills(ctx, node, frame, &mut shape)?;
                if has_visible_effect(node, |k| matches!(k, EffectKind::InnerShadow { .. }))
                    && let Some(source) = shape.effect_source(ctx, world_ts)?
                {
                    record_inner_shadows(ctx, node, source)?;
                }
                deferred_strokes = Some(prepared);
            } else if prepared.has_geometry() {
                ctx.collect_node_paint_diagnostics(node, true, false)?;
                deferred_strokes = Some(prepared);
            } else {
                ctx.collect_node_paint_diagnostics(node, true, true)?;
            }
        }
    }

    record_node_children(ctx, occ, frame, &mut shape)?;

    if let Some(prepared) = deferred_strokes
        && !node.strokes.is_empty()
    {
        let shape_ref = shape.recorded(ctx)?;
        emit_node_strokes(ctx, node, world_ts, w, h, shape_ref, prepared)?;
    }
    Ok(())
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
) -> DesignResult<()> {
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
            ctx.builder.push_cmd(PaintCmd::DropShadow {
                source,
                color,
                offset: [offset_x, offset_y],
                radius,
                spread,
                show_behind_node: show_shadow_behind_node,
                blend_mode: effect.blend_mode,
            })?;
        }
    }
    Ok(())
}

pub(super) fn record_inner_shadows(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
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
mod tests {
    use super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
    use super::*;
    use crate::ir::{AutoLayout, ColorRgba, Effect, LayoutBox, Stroke, StrokeAlign, VectorData};
    use crate::raster::display_list::DisplayList;

    const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

    fn effect(kind: EffectKind) -> Effect {
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
        }
    }

    fn drop_shadow() -> Effect {
        effect(EffectKind::DropShadow {
            color: ColorRgba::default(),
            offset_x: 1.0,
            offset_y: 2.0,
            radius: 4.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        })
    }

    fn inner_shadow() -> Effect {
        effect(EffectKind::InnerShadow {
            color: ColorRgba::default(),
            offset_x: 1.0,
            offset_y: 2.0,
            radius: 4.0,
            spread: 0.0,
        })
    }

    fn filled(id: &str, red: f32) -> NodeRecord {
        let mut n = node(id, NodeKind::Rectangle, [1.0, 2.0, 10.0, 10.0], &[]);
        n.fills = vec![solid(red)];
        n
    }

    fn fill_reds(list: &DisplayList) -> Vec<f32> {
        list.commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCmd::FillPath {
                    paint: crate::raster::display_list::ResolvedPaint::Solid(c),
                    ..
                } => Some(c.r),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn frame_orders_effects_fills_clipped_children_and_deferred_strokes() {
        let mut root = node("root", NodeKind::Frame, BOX, &["a", "b"]);
        root.fills = vec![solid(0.25)];
        root.clips_content = true;
        root.effects = vec![
            inner_shadow(),
            drop_shadow(),
            effect(EffectKind::BackgroundBlur { radius: 6.0 }),
        ];
        root.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 2.0,
            align: StrokeAlign::Center,
            ..Stroke::default()
        }];
        root.auto_layout = Some(AutoLayout {
            reverse_z_index: true,
            ..AutoLayout::default()
        });
        let list = record_root(
            vec![root, filled("a", 0.5), filled("b", 0.75)],
            &ResolvedView::default(),
            "root",
        );
        assert_eq!(
            command_tags(&list),
            [
                "begin", "bgblur", "drop", "fill", "inner", "clip", "begin", "fill", "end",
                "begin", "fill", "end", "unclip", "stroke", "end"
            ]
        );
        assert_eq!(fill_reds(&list), [0.25, 0.75, 0.5]);
        assert!(matches!(
            list.commands[0],
            PaintCmd::BeginSubtree { end_index: 14, .. }
        ));
        assert!(matches!(
            list.commands[6],
            PaintCmd::BeginSubtree { end_index: 8, .. }
        ));
        let PaintCmd::FillPath { transform, .. } = &list.commands[7] else {
            panic!("expected child fill");
        };
        assert_eq!((transform.m02, transform.m12), (11.0, 22.0));
    }

    #[test]
    fn layers_follow_blend_opacity_and_blur_rules() {
        let blurs = vec![
            effect(EffectKind::BackgroundBlur { radius: 6.0 }),
            effect(EffectKind::LayerBlur { radius: 3.0 }),
        ];
        let mut pass = filled("n", 0.5);
        (pass.opacity, pass.effects) = (0.5, blurs.clone());
        let list = record_root(vec![pass.clone()], &ResolvedView::default(), "n");
        assert_eq!(
            command_tags(&list),
            ["begin", "pass", "bgblur", "fill", "unpass", "end"]
        );
        let PaintCmd::PushPassThroughLayer {
            opacity,
            layer_blur_radius,
            max_bg_blur_radius,
            roi_scene_bounds,
        } = &list.commands[1]
        else {
            panic!("expected pass-through layer");
        };
        assert_eq!(
            (*opacity, *layer_blur_radius, *max_bg_blur_radius),
            (0.5, Some(3.0), 6.0)
        );
        assert_eq!(*roi_scene_bounds, Some([-2.0, -1.0, 14.0, 15.0]));

        pass.blend_mode = BlendMode::Multiply;
        let list = record_root(vec![pass], &ResolvedView::default(), "n");
        assert_eq!(
            command_tags(&list),
            ["begin", "iso", "fill", "uniso", "end"]
        );
        assert!(matches!(
            &list.commands[1],
            PaintCmd::PushIsolatedLayer { blend_mode: BlendMode::Multiply, bg_blurs, .. }
                if bg_blurs.len() == 1 && bg_blurs[0].radius == 6.0
        ));

        let mut normal = filled("n", 0.5);
        normal.blend_mode = BlendMode::Normal;
        let leaf = record_root(vec![normal.clone()], &ResolvedView::default(), "n");
        assert_eq!(command_tags(&leaf), ["begin", "fill", "end"]);
        normal.opacity = 0.0;
        let hidden = record_root(vec![normal], &ResolvedView::default(), "n");
        assert!(hidden.commands.is_empty());
    }

    #[test]
    fn sibling_masks_wrap_following_siblings_until_next_mask() {
        let mut alpha = filled("m1", 0.1);
        alpha.is_mask = true;
        let mut vector = node("m2", NodeKind::Rectangle, [0.0; 4], &[]);
        (vector.is_mask, vector.mask_kind) = (true, Some(MaskKind::Vector));
        let root = node("root", NodeKind::Group, BOX, &["m1", "a", "m2", "b"]);
        let list = record_root(
            vec![root, alpha, filled("a", 0.5), vector, filled("b", 0.75)],
            &ResolvedView::default(),
            "root",
        );
        assert_eq!(
            command_tags(&list),
            [
                "begin", "mask", "begin", "fill", "end", "masked", "begin", "fill", "end",
                "unmask", "mask", "masked", "begin", "fill", "end", "unmask", "end"
            ]
        );
        let PaintCmd::PushMaskGroup {
            kind: MaskKind::Vector,
            vector_mask: Some((path, _, _)),
        } = &list.commands[10]
        else {
            panic!("expected vector mask");
        };
        assert!(list.path(*path).unwrap().is_empty());
    }

    #[test]
    fn vector_fills_keep_per_subpath_windings() {
        let mut v = node("v", NodeKind::Vector, BOX, &[]);
        v.fills = vec![solid(0.5)];
        v.vector = Some(VectorData {
            path_commands: vec![
                "M0 0L10 0L10 10Z".to_owned(),
                "M20 0L30 0L30 10Z".to_owned(),
            ],
            path_winding_rules: vec!["NONZERO".to_owned(), "EVENODD".to_owned()],
            ..VectorData::default()
        });
        let list = record_root(vec![v], &ResolvedView::default(), "v");
        let rules: Vec<_> = list
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCmd::FillPath { fill_rule, .. } => Some(*fill_rule),
                _ => None,
            })
            .collect();
        assert_eq!(rules, [PathFillRule::NonZero, PathFillRule::EvenOdd]);
    }

    #[test]
    fn image_fallback_and_cull_bounds() {
        let mut resolved = ResolvedView::default();
        resolved.layout.insert(
            OccurrenceId::new("img"),
            LayoutBox {
                x: 10.0,
                y: 20.0,
                width: 40.0,
                height: 30.0,
                render_x: 8.0,
                render_y: 18.0,
                render_width: 44.0,
                render_height: 34.0,
            },
        );
        let mut img = node("img", NodeKind::Image, BOX, &[]);
        let missing = record_root(vec![img.clone()], &resolved, "img");
        assert_eq!(command_tags(&missing), ["begin", "end"]);
        assert_eq!(missing.diagnostics[0].code, "MissingImageAsset");

        img.image_asset = Some("hash".to_owned());
        let list = record_root(vec![img], &resolved, "img");
        assert_eq!(command_tags(&list), ["begin", "fill", "end"]);
        assert!(matches!(
            list.commands[0],
            PaintCmd::BeginSubtree {
                cull_bounds: Some([8.0, 18.0, 52.0, 52.0]),
                end_index: 2
            }
        ));
    }
}
