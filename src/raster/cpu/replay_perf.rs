//! Maps drawn CPU display-list commands to profiler `PaintOp` spans.

use crate::perf::{self, OpGuard, PaintOp};
use crate::raster::display_list::{PaintCmd, ResolvedPaint};

#[inline]
pub(super) fn cmd_op(cmd: &PaintCmd) -> Option<OpGuard> {
    // Counts each executed draw (per band and per 4x pass, plus real CPU work from pattern/SVG callers).
    if !perf::is_active() {
        return None;
    }
    command_paint_op(cmd).map(perf::op)
}

pub(super) fn command_paint_op(cmd: &PaintCmd) -> Option<PaintOp> {
    match cmd {
        PaintCmd::FillPath { paint, opacity, .. }
        | PaintCmd::FillBoolean { paint, opacity, .. } => {
            (*opacity > 0.0).then(|| paint_op_for_fill(paint))
        }
        PaintCmd::StrokePath { paint, opacity, .. } => {
            (*opacity > 0.0).then(|| paint_op_for_stroke(paint))
        }
        PaintCmd::StrokeBoolean {
            paint,
            weight,
            opacity,
            ..
        } => (*opacity > 0.0 && weight.is_finite() && *weight > 0.0)
            .then(|| paint_op_for_stroke(paint)),
        PaintCmd::DrawSvgIcon { .. } => Some(PaintOp::Fill),
        PaintCmd::DrawInlineImage {
            node_size, opacity, ..
        } => (*opacity > 0.0 && node_size[0] > 0.0 && node_size[1] > 0.0).then_some(PaintOp::Image),
        PaintCmd::DropShadow { .. } | PaintCmd::InnerShadow { .. } => Some(PaintOp::Shadow),
        PaintCmd::BeginSubtree { .. }
        | PaintCmd::EndSubtree
        | PaintCmd::PushClip { .. }
        | PaintCmd::PopClip
        | PaintCmd::PushIsolatedLayer { .. }
        | PaintCmd::PopIsolatedLayer
        | PaintCmd::PushPassThroughLayer { .. }
        | PaintCmd::PopPassThroughLayer
        | PaintCmd::PushMaskGroup { .. }
        | PaintCmd::BeginMaskContent
        | PaintCmd::PopMaskGroup
        | PaintCmd::BackgroundBlur { .. }
        | PaintCmd::Glass { .. }
        | PaintCmd::ApplyNoise { .. } => None,
    }
}

fn paint_op_for_fill(paint: &ResolvedPaint) -> PaintOp {
    if matches!(paint, ResolvedPaint::Image { .. }) {
        PaintOp::Image
    } else {
        PaintOp::Fill
    }
}

fn paint_op_for_stroke(paint: &ResolvedPaint) -> PaintOp {
    if matches!(paint, ResolvedPaint::Image { .. }) {
        PaintOp::Image
    } else {
        PaintOp::Stroke
    }
}

#[cfg(test)]
#[path = "replay_perf_tests.rs"]
mod tests;
