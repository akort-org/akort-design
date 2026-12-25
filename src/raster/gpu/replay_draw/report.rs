//! What a command reports even where no window shows it.

use super::paint::{report_unusable_image, resolve_paint};
use super::{DrawPaint, stroke_res_scale, svg_icon_image};
use crate::error::DesignResult;
use crate::raster::display_list::{DisplayList, PaintCmd, ResolvedPaint};
use crate::raster::gpu::replay::path_data;
use crate::raster::gpu::replay_state::GpuReplaySession;

fn may_report(paint: &ResolvedPaint) -> bool {
    !matches!(paint, ResolvedPaint::Solid(_) | ResolvedPaint::Constant(_))
}

/// Whether [`report_undrawn`] has anything to look at in `cmd`.
pub fn reports_undrawn(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::FillPath { paint, .. }
        | PaintCmd::StrokePath { paint, .. }
        | PaintCmd::FillBoolean { paint, .. }
        | PaintCmd::StrokeBoolean { paint, .. } => may_report(paint),
        PaintCmd::DrawSvgIcon { .. } => true,
        _ => false,
    }
}

/// Adds what drawing `cmd`, whose index is `idx`, would say about its paint; draws nothing.
pub fn report_undrawn(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    idx: usize,
    cmd: &PaintCmd,
) -> DesignResult<()> {
    let (paint, transform, node_size, opacity) = match cmd {
        PaintCmd::DrawSvgIcon {
            tinted_svg,
            transform,
            svg_size,
            node_size,
        } => {
            return svg_icon_image(session, tinted_svg, *transform, *svg_size, *node_size)
                .map(|_| ());
        }
        PaintCmd::FillPath {
            path,
            transform,
            node_size,
            paint,
            opacity,
            ..
        } if !path_data(dl, *path)?.is_empty() => (paint, transform, node_size, opacity),
        PaintCmd::StrokePath {
            path,
            transform,
            node_size,
            stroke,
            paint,
            opacity,
            ..
        } => {
            let base = path_data(dl, *path)?.cubic();
            if *opacity <= 0.0 || base.is_empty() {
                return Ok(());
            }
            report_unusable_image(session, paint)?;
            let scale = stroke_res_scale(&session.canvas_ts(*transform)?);
            if session
                .expanded_stroke(idx, base, *node_size, stroke, scale)?
                .is_none()
            {
                return Ok(());
            }
            (paint, transform, node_size, opacity)
        }
        PaintCmd::FillBoolean {
            transform,
            node_size,
            paint,
            opacity,
            ..
        }
        | PaintCmd::StrokeBoolean {
            transform,
            node_size,
            paint,
            opacity,
            ..
        } => (paint, transform, node_size, opacity),
        _ => return Ok(()),
    };
    let paint = DrawPaint {
        transform: *transform,
        node_size: *node_size,
        paint,
        blend_mode: Default::default(),
        opacity: *opacity,
    };
    resolve_paint(session, dl, &paint).map(|_| ())
}
