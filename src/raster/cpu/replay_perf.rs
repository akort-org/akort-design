//! Maps drawn CPU display-list commands to profiler `PaintOp` spans after culling.

use crate::perf::{self, OpGuard, PaintOp};
use crate::raster::display_list::ResolvedPaint;

#[inline]
pub(super) fn fill_op(paint: &ResolvedPaint) -> Option<OpGuard> {
    if !perf::is_active() {
        return None;
    }
    Some(perf::op(paint_op_for_fill(paint)))
}

#[inline]
pub(super) fn stroke_op(paint: &ResolvedPaint) -> Option<OpGuard> {
    if !perf::is_active() {
        return None;
    }
    Some(perf::op(paint_op_for_stroke(paint)))
}

#[inline]
pub(super) fn boolean_op(is_stroke: bool, paint: &ResolvedPaint) -> Option<OpGuard> {
    if !perf::is_active() {
        return None;
    }
    let op = if is_stroke {
        paint_op_for_stroke(paint)
    } else {
        paint_op_for_fill(paint)
    };
    Some(perf::op(op))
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
