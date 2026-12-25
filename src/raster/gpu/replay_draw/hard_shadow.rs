//! Shadows without blur, drawn as solid shapes under clips, so that every sample is either in the shadow or not.

use std::sync::Arc;

use super::paint::resolve_paint;
use super::{DrawPaint, fill_path};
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

/// Draws the shadow that all of `cast` share, moved by `offset` canvas pixels, of a node that is what all of `own` share.
pub fn draw_hard_shadow(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    [cast, own]: [&[ShadowOutline]; 2],
    offset: [f64; 2],
    kind: HardShadow,
    (color, blend_mode): (ColorRgba, BlendMode),
) -> DesignResult<()> {
    // Every shape as its outline and whether it is moved; the shadow is what `inside` share without what `outside` share.
    let shapes = |outlines: &[ShadowOutline], is_moved: bool| -> Vec<(ShadowOutline, bool)> {
        outlines
            .iter()
            .map(|outline| (*outline, is_moved))
            .collect()
    };
    let (inside, outside) = match kind {
        HardShadow::Drop { shows_behind: true } => (shapes(cast, true), Vec::new()),
        HardShadow::Drop {
            shows_behind: false,
        } => (shapes(cast, true), shapes(own, false)),
        HardShadow::Inner => (shapes(own, false), shapes(cast, true)),
    };
    let Some((painted, others)) = inside.split_last() else {
        return Ok(());
    };
    let ((path, rule, transform), is_moved) = *painted;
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
    if is_moved {
        ready.canvas_ts = ready.canvas_ts.moved(offset);
    }
    let path = path_data(dl, path)?;
    // The first shape of `outside` that a sample is not in decides which of the draws has it, so no sample is drawn twice.
    for left_out in 0..outside.len().max(1) {
        let within = outside.iter().take(left_out).chain(others);
        let mut clips: Vec<_> = within.map(|shape| (*shape, false)).collect();
        clips.extend(outside.get(left_out).map(|shape| (*shape, true)));
        let count = clips.len();
        for (((path, rule, ts), is_moved), is_inverted) in clips {
            let mut canvas_ts = session.canvas_ts(ts)?;
            if is_moved {
                canvas_ts = canvas_ts.moved(offset);
            }
            let clip = session.flatten(path_data(dl, path)?, rule, &canvas_ts)?;
            session.push_clip(Arc::new(clip), is_inverted)?;
        }
        fill_path(session, path, rule, &ready, blend_mode)?;
        for _ in 0..count {
            session.pop_clip()?;
        }
    }
    Ok(())
}
