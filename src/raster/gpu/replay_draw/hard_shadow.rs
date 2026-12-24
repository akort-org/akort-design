//! Shadows without blur, drawn as solid shapes under clips, so that every sample is either in the shadow or not.

use super::paint::resolve_paint;
use super::{DrawPaint, fill_path, with_clip};
use crate::error::DesignResult;
use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::raster::display_list::{DisplayList, PathFillRule, PathId, ResolvedPaint};
use crate::raster::gpu::replay::path_data;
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
