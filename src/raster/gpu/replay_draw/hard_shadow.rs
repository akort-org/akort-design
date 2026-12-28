//! Shadows without blur, drawn as solid shapes under clips or through masks of samples, so that every sample is either in the shadow or not.

use super::boolean::combine_masks;
use super::coverage::{boolean_bounds, moved_boolean};
use super::encode::PixelRect;
use super::paint::resolve_paint;
use super::{DrawPaint, Shape, fill_path, paint_shape, with_clip};
use crate::error::DesignResult;
use crate::ir::{BlendMode, BooleanOp, ColorRgba, Transform2D};
use crate::raster::display_list::{BooleanId, DisplayList, PathFillRule, PathId, ResolvedPaint};
use crate::raster::gpu::replay::{boolean_expr, path_data};
use crate::raster::gpu::replay_effects::Region;
use crate::raster::gpu::replay_state::GpuReplaySession;

/// An outline of the display list and where it lies in the scene.
pub type ShadowOutline = (PathId, PathFillRule, Transform2D);

#[derive(Debug, Clone, Copy)]
pub enum HardShadow {
    /// Hidden by the node itself unless it shows behind it.
    Drop { shows_behind: bool },
    /// The part of the node that the moved outline leaves.
    Inner,
}

/// Draws the shadow of `cast`, moved by `offset` canvas pixels, of a node whose own outline is `own`.
pub fn draw_hard_shadow(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    [cast, own]: [ShadowOutline; 2],
    offset: [f64; 2],
    kind: HardShadow,
    (color, blend_mode): (ColorRgba, BlendMode),
) -> DesignResult<()> {
    let ((cast_path, cast_rule, cast_ts), (own_path, own_rule, own_ts)) = (cast, own);
    let (paint, transform) = match kind {
        HardShadow::Drop { .. } => (cast, cast_ts),
        HardShadow::Inner => (own, own_ts),
    };
    let solid = ResolvedPaint::Solid(color);
    let solid = DrawPaint {
        transform,
        node_size: [1.0; 2],
        paint: &solid,
        blend_mode,
        opacity: 1.0,
    };
    let Some(mut ready) = resolve_paint(session, dl, &solid)? else {
        return Ok(());
    };
    let clip = match kind {
        HardShadow::Drop { shows_behind } => {
            ready.canvas_ts = ready.canvas_ts.moved(offset);
            if shows_behind {
                None
            } else {
                let canvas_ts = session.canvas_ts(own_ts)?;
                Some(session.flatten(path_data(dl, own_path)?, own_rule, &canvas_ts)?)
            }
        }
        HardShadow::Inner => {
            let canvas_ts = session.canvas_ts(cast_ts)?.moved(offset);
            Some(session.flatten(path_data(dl, cast_path)?, cast_rule, &canvas_ts)?)
        }
    };
    let (path, rule, _) = paint;
    let path = path_data(dl, path)?;
    match clip {
        Some(clip) => with_clip(session, clip, true, |s| {
            fill_path(s, path, rule, &ready, blend_mode)
        }),
        None => fill_path(session, path, rule, &ready, blend_mode),
    }
}

/// [`draw_hard_shadow`] of a Boolean, which both casts the shadow and is the outline of the node.
pub fn draw_hard_boolean_shadow(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    id: BooleanId,
    offset: [f64; 2],
    kind: HardShadow,
    (color, blend_mode): (ColorRgba, BlendMode),
) -> DesignResult<()> {
    let Some(own) = boolean_bounds(session, dl, boolean_expr(dl, id)?, dl.boolean_anchor(id), 0)?
    else {
        return Ok(());
    };
    let frame = Region::full(session.current_frame()?.size);
    let Some(wanted) = session.needed_area(frame.min, frame.max)? else {
        return Ok(());
    };
    let reach = match kind {
        HardShadow::Drop { .. } => {
            let [least, most] =
                [f64::floor, f64::ceil].map(|round| offset.map(|v| round(v) as i32));
            own.shifted(least).union(own.shifted(most))
        }
        HardShadow::Inner => own,
    };
    let area = reach.intersect(PixelRect::of(Region::of(wanted)));
    if area.is_empty() {
        return Ok(());
    }
    let cast = moved_boolean(session, dl, id, area, offset)?;
    let own = match kind {
        HardShadow::Drop { shows_behind: true } => None,
        _ => moved_boolean(session, dl, id, area, [0.0; 2])?,
    };
    let (shown, hidden) = match kind {
        HardShadow::Drop { .. } => (cast, own),
        HardShadow::Inner => (own, cast),
    };
    let mask = match (shown, hidden) {
        (None, _) => return Ok(()),
        (Some(shown), None) => shown,
        (Some(shown), Some(hidden)) => {
            combine_masks(session, BooleanOp::Subtract, &shown, &hidden, area.size())?
        }
    };
    let solid = ResolvedPaint::Solid(color);
    let solid = DrawPaint {
        transform: Transform2D::identity(),
        node_size: [1.0; 2],
        paint: &solid,
        blend_mode,
        opacity: 1.0,
    };
    let Some(ready) = resolve_paint(session, dl, &solid)? else {
        return Ok(());
    };
    let shape = Shape::Mask {
        texture: &mask,
        corner: area.min,
        area,
    };
    paint_shape(session, shape, &ready, blend_mode)
}
