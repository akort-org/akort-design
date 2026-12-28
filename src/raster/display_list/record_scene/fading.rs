//! Fading gradient (and later image) casters for unspread blurred drop shadows.

use crate::error::DesignResult;
use crate::ir::{EffectKind, ImageScaleMode, NodeKind, NodeRecord, Transform2D};
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::run_own_color;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;
use super::super::{
    BooleanExpr, DisplayListBuilder, EffectSource, FadingFill, PathId, ResolvedPaint,
};
use super::closed_form::{fades_without_spread, visible_strokes};
use super::shadows::painted_spread;

/// Whether `node` has a visible blurred drop shadow without a painted spread.
pub(super) fn has_blurred_unspread_drop_shadow(node: &NodeRecord) -> bool {
    node.effects.iter().any(|effect| {
        effect.visible
            && matches!(
                effect.kind,
                EffectKind::DropShadow { radius, spread, .. }
                    if radius.is_finite() && radius > 0.0 && painted_spread(node, spread) == 0.0
            )
    })
}

/// Resolves every visible fading gradient fill of `node`; `None` if any visible fill is solid or non-gradient.
fn resolve_fading_gradients(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    node_size: [f32; 2],
    node_transform: Transform2D,
) -> DesignResult<Option<FadingFill>> {
    let mut paints = Vec::new();
    for fill in node.fills.iter().filter(|fill| is_visible_paint(fill)) {
        let Some(found) = ctx.resolve_paint(fill, node.id.as_str())? else {
            return Ok(None);
        };
        if let Some(color) = found.paint.constant_color() {
            if color.a <= 0.0 {
                continue;
            }
            return Ok(None);
        }
        let is_gradient = matches!(
            found.paint,
            ResolvedPaint::LinearGradient { .. }
                | ResolvedPaint::RadialGradient { .. }
                | ResolvedPaint::AngularGradient { .. }
                | ResolvedPaint::DiamondGradient { .. }
        );
        if !is_gradient {
            return Ok(None);
        }
        paints.push((found.paint, found.opacity));
    }
    Ok((!paints.is_empty()).then_some(FadingFill {
        paints,
        node_size,
        node_transform,
    }))
}

/// Clones `own_shape` to a dedicated path carrying the node's fading gradients so strokes and clips keep the unmasked outline.
pub(super) fn clone_fading_shape(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    own_shape: Option<EffectSource>,
    (node_size, node_transform): ([f32; 2], Transform2D),
) -> DesignResult<Option<EffectSource>> {
    if !fades_without_spread(node, 0.0) || !has_blurred_unspread_drop_shadow(node) {
        return Ok(own_shape);
    }
    let Some(EffectSource::Path {
        path,
        fill_rule,
        transform,
    }) = own_shape
    else {
        return Ok(own_shape);
    };
    let Some(fill) = resolve_fading_gradients(ctx, node, node_size, node_transform)? else {
        return Ok(own_shape);
    };
    let Some(data) = ctx.builder.path(path).cloned() else {
        return Ok(own_shape);
    };
    let rounded = ctx.builder.rounded_rect(path);
    let fading_path = ctx.builder.push_rounded_path(data, rounded)?;
    ctx.builder.set_fading_fill(fading_path, fill)?;
    Ok(Some(EffectSource::Path {
        path: fading_path,
        fill_rule,
        transform,
    }))
}

fn collect_leaf_paths(builder: &DisplayListBuilder, source: EffectSource, out: &mut Vec<PathId>) {
    fn walk(expr: &BooleanExpr, out: &mut Vec<PathId>) {
        match expr {
            BooleanExpr::Leaf { path, .. } => out.push(*path),
            BooleanExpr::Combine { children, .. } => {
                for child in children {
                    walk(child, out);
                }
            }
        }
    }
    match source {
        EffectSource::Path { path, .. } | EffectSource::RoundRect { path, .. } => out.push(path),
        EffectSource::SpreadPath { spread_path, .. } => out.push(spread_path),
        EffectSource::Boolean(id) | EffectSource::SpreadBoolean { cast: id, .. } => {
            if let Some(expr) = builder.boolean(id) {
                walk(expr, out);
            }
        }
    }
}

fn text_has_mixed_paint(ctx: &RecordContext<'_>, node: &NodeRecord) -> bool {
    if visible_strokes(node).next().is_some() {
        return true;
    }
    let Some(text) = node.text.as_ref() else {
        return false;
    };
    if text.default_style.decoration_look.color.is_some() {
        return true;
    }
    text.runs.iter().any(|run| {
        run.style.decoration_look.color.is_some()
            || run_own_color(ctx.doc, ctx.resolved, text, Some(&run.style)).is_some()
    })
}

/// Records `FadingFill` for a node whose visible fills are all images, so replay can test for transparent texels.
pub(super) fn note_fading_image(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    path: PathId,
    (node_size, node_transform): ([f32; 2], Transform2D),
) -> DesignResult<()> {
    if ctx.builder.has_fading_fill(path) {
        return Ok(());
    }
    let Some(fill) = resolve_fading_images(ctx, node, node_size, node_transform)? else {
        return Ok(());
    };
    ctx.builder.set_fading_fill(path, fill)
}

fn resolve_fading_images(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    node_size: [f32; 2],
    node_transform: Transform2D,
) -> DesignResult<Option<FadingFill>> {
    let mut visible = node
        .fills
        .iter()
        .filter(|fill| is_visible_paint(fill))
        .peekable();
    if visible.peek().is_none() {
        let Some(asset_hash) = node
            .image_asset
            .as_deref()
            .filter(|_| node.kind == NodeKind::Image)
        else {
            return Ok(None);
        };
        let paint = ResolvedPaint::Image {
            asset_hash: asset_hash.to_owned(),
            node_id: node.id.as_str().to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: QuarterTurns::default(),
            filters: None,
            is_video_poster: false,
            is_direct: false,
        };
        return Ok(Some(FadingFill {
            paints: vec![(paint, 1.0)],
            node_size,
            node_transform,
        }));
    }
    let mut paints = Vec::new();
    for fill in visible {
        let Some(found) = ctx.resolve_paint(fill, node.id.as_str())? else {
            return Ok(None);
        };
        if found.paint.constant_color().is_some_and(|c| c.a <= 0.0) {
            continue;
        }
        if !matches!(found.paint, ResolvedPaint::Image { .. }) {
            return Ok(None);
        }
        paints.push((found.paint, found.opacity));
    }
    Ok((!paints.is_empty()).then_some(FadingFill {
        paints,
        node_size,
        node_transform,
    }))
}

/// Lets a drop shadow without a spread fall only from where the gradients or transparent images of the node show; reports one for which that is not known.
pub(super) fn note_fading_fill(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source: EffectSource,
    (node_size, node_transform): ([f32; 2], Transform2D),
    (effect, spread): (usize, f32),
) -> DesignResult<()> {
    if let EffectSource::Path { path, .. } | EffectSource::SpreadPath { path, .. } = source {
        note_fading_image(ctx, node, path, (node_size, node_transform))?;
    }
    if !fades_without_spread(node, spread) {
        return Ok(());
    }
    let mut leaves = Vec::new();
    collect_leaf_paths(&ctx.builder, source, &mut leaves);
    if leaves.iter().any(|&path| ctx.builder.has_fading_fill(path)) {
        return Ok(());
    }
    let is_text = matches!(node.kind, NodeKind::Text | NodeKind::TextPath);
    if is_text && text_has_mixed_paint(ctx, node) {
        return emit_approximated(ctx, node, effect);
    }
    let can_attach = is_text || matches!(source, EffectSource::Path { .. });
    if can_attach {
        let Some(fill) = resolve_fading_gradients(ctx, node, node_size, node_transform)? else {
            return Ok(());
        };
        for path in leaves {
            ctx.builder.set_fading_fill(path, fill.clone())?;
        }
        return Ok(());
    }
    emit_approximated(ctx, node, effect)
}

fn emit_approximated(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    effect: usize,
) -> DesignResult<()> {
    let message = format!(
        "effect {} (drop shadow) is cast by the whole outline of this layer, also where its gradients show nothing",
        effect + 1
    );
    ctx.emit_diag("ShadowContentApproximated", node.id.as_str(), message)
}
