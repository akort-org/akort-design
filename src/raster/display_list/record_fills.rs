//! The paints of one node as Figma draws them: a solid and a constant gradient over it in one store if they are all the paints,
//! else each on its own.

use std::borrow::Cow;

use crate::error::DesignResult;
use crate::ir::{BlendMode, ColorRgba, NodeRecord, Paint, PaintKind, Transform2D};
use crate::raster::exact::store;

use super::record_ctx::{RecordContext, ResolvedPaintCmd, constant_color};
use super::record_scene::record_path_fill;
use super::{PaintCmd, PathFillRule, PathId, ResolvedPaint};

/// Paints that reach the canvas in one draw.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum FillLayer<'n> {
    Constant(ResolvedPaintCmd),
    Varying(Cow<'n, Paint>),
}

pub(crate) fn is_visible_paint(paint: &Paint) -> bool {
    let clear = matches!(&paint.kind, PaintKind::Solid { color, .. } if color.a <= 0.0);
    paint.visible && paint.opacity > 0.0 && !clear
}

/// Whether the mode is a plain source-over.
pub(super) fn is_plain(mode: BlendMode) -> bool {
    matches!(mode, BlendMode::Normal | BlendMode::PassThrough)
}

fn flat_color(paint: &Paint) -> Option<ColorRgba> {
    match &paint.kind {
        PaintKind::Solid { color, .. } => Some(*color),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            constant_color(stops.iter().map(|stop| stop.color))
        }
        PaintKind::Image { .. }
        | PaintKind::Video { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Custom { .. } => None,
    }
}

fn premultiplied(color: ColorRgba, opacity: f32) -> [f32; 4] {
    let alpha = (color.a * opacity).clamp(0.0, 1.0);
    let [r, g, b] = [color.r, color.g, color.b].map(|c| c.clamp(0.0, 1.0) * alpha);
    [r, g, b, alpha]
}

/// Puts `color` on top of `below` before anything is stored.
fn composed(below: Option<ResolvedPaintCmd>, color: ColorRgba, opacity: f32) -> ResolvedPaintCmd {
    let top = premultiplied(color, opacity);
    let below = match below {
        // Nothing shows through an opaque colour.
        Some(below) if top[3] < 1.0 => match below.paint {
            ResolvedPaint::Solid(color) => Some(premultiplied(color, below.opacity)),
            ResolvedPaint::Constant(color) => Some(color),
            _ => None,
        },
        _ => None,
    };
    let (paint, opacity) = match below {
        Some(below) => {
            let sum = std::array::from_fn(|c| top[c] + below[c] * (1.0 - top[3]));
            (ResolvedPaint::Constant(sum), 1.0)
        }
        None => (ResolvedPaint::Solid(color), opacity),
    };
    ResolvedPaintCmd {
        paint,
        blend_mode: BlendMode::Normal,
        opacity,
    }
}

/// The visible `paints` of a node with the layer blend mode `node_mode`, bottom to top.
///
/// Only a solid and a constant gradient right above it join, and only if the node shows no other paint: of Figma's 16 cells
/// with stacks of constant paints (`st-*`, `c-st-*`), all agree with this and with no other grouping.
///
/// Unless the node passes through, its lowest paint meets an empty layer, so that the mode of this paint has no effect.
pub(super) fn fill_layers<'n>(
    paints: impl IntoIterator<Item = &'n Paint>,
    node_mode: BlendMode,
) -> Vec<FillLayer<'n>> {
    let mut layers: Vec<FillLayer<'n>> = Vec::new();
    let visible: Vec<&Paint> = (paints.into_iter())
        .filter(|paint| is_visible_paint(paint))
        .collect();
    let is_solid = |paint: &Paint| matches!(paint.kind, PaintKind::Solid { .. });
    let is_pair = matches!(visible[..], [low, high] if is_solid(low) && !is_solid(high));
    for (at, paint) in visible.into_iter().enumerate() {
        let meets_nothing = at == 0 && node_mode != BlendMode::PassThrough;
        let mode = if meets_nothing || is_plain(paint.blend_mode) {
            BlendMode::Normal
        } else {
            paint.blend_mode
        };
        let Some(color) = flat_color(paint) else {
            let mut paint = Cow::Borrowed(paint);
            if paint.blend_mode != mode {
                paint.to_mut().blend_mode = mode;
            }
            layers.push(FillLayer::Varying(paint));
            continue;
        };
        let opacity = paint.opacity.clamp(0.0, 1.0);
        // An opaque paint hides the flat ones below it.
        let folds = mode == BlendMode::Normal && (is_pair || color.a * opacity >= 1.0);
        let joins = |layer: &mut FillLayer<'n>| {
            folds
                && matches!(layer, FillLayer::Constant(cmd) if cmd.blend_mode == BlendMode::Normal)
        };
        let below = match layers.pop_if(joins) {
            Some(FillLayer::Constant(cmd)) => Some(cmd),
            _ => None,
        };
        let cmd = composed(below, color, opacity);
        layers.push(FillLayer::Constant(ResolvedPaintCmd {
            blend_mode: mode,
            ..cmd
        }));
    }
    layers
}

/// Whether one of the fills leaves nothing of what lies below it.
pub(super) fn has_opaque_fill(node: &NodeRecord) -> bool {
    fill_layers(&node.fills, node.blend_mode)
        .iter()
        .any(|layer| match layer {
            FillLayer::Constant(cmd) if cmd.blend_mode == BlendMode::Normal => {
                let alpha = cmd.paint.constant_color().map_or(0.0, |color| color.a);
                store(alpha * cmd.opacity) == 255
            }
            _ => false,
        })
}

/// Resolves the paints and hands each draw to `emit`.
pub(super) fn resolve_layers(
    ctx: &mut RecordContext<'_>,
    layers: Vec<FillLayer<'_>>,
    node_id: &str,
    mut emit: impl FnMut(&mut RecordContext<'_>, ResolvedPaintCmd) -> DesignResult<()>,
) -> DesignResult<()> {
    for layer in layers {
        let resolved = match layer {
            FillLayer::Constant(cmd) => Some(cmd),
            FillLayer::Varying(paint) => ctx.resolve_paint(&paint, node_id)?,
        };
        if let Some(resolved) = resolved {
            emit(ctx, resolved)?;
        }
    }
    Ok(())
}

/// Fills `targets` with everything that the fills of `node` show.
pub(super) fn record_path_fills(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    targets: &[(PathId, PathFillRule)],
    transform: Transform2D,
    node_size: [f32; 2],
) -> DesignResult<()> {
    for layer in fill_layers(&node.fills, node.blend_mode) {
        match layer {
            FillLayer::Constant(cmd) => push_fills(ctx, &cmd, targets, transform, node_size)?,
            FillLayer::Varying(paint) => {
                record_path_fill(ctx, node, &paint, targets, transform, node_size)?;
            }
        }
    }
    Ok(())
}

pub(super) fn push_fills(
    ctx: &mut RecordContext<'_>,
    cmd: &ResolvedPaintCmd,
    targets: &[(PathId, PathFillRule)],
    transform: Transform2D,
    node_size: [f32; 2],
) -> DesignResult<()> {
    for &(path, fill_rule) in targets {
        ctx.builder.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule,
            transform,
            node_size,
            paint: cmd.paint.clone(),
            blend_mode: cmd.blend_mode,
            opacity: cmd.opacity,
        })?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "record_fills_tests.rs"]
mod tests;
