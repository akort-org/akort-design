//! Shape fill recording extracted from `record_scene.rs`.

use crate::error::DesignResult;
use crate::ir::{BlendMode, ImageScaleMode, NodeKind, NodeRecord, Paint, PaintKind, Transform2D};
use crate::raster::fill_rule_from_str;
use crate::raster::geometry::scale_vector_path_for_node;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::{push_fills, record_path_fills};
use super::super::record_pattern::try_record_pattern_fill;
use super::super::{
    PathData, PathFillRule, PathId, ResolvedPaint, RoundedOutline,
    inset_fill_path_for_opaque_inside_stroke,
};
use super::{NodeFrame, ShapePath};

pub(super) fn record_shape_fills(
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

pub(in crate::raster::display_list) fn record_path_fill(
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
