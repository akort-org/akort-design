use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, Stroke as SkiaStroke};

use super::STROKE_PLAIN_SEGMENT_EST_BYTES;
use super::caps::{CapShape, line_ends, push_cap};
use crate::error::{DesignError, DesignResult};
use crate::ir::{Stroke, StrokeCap};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

pub(crate) fn build_arrow_caps_path_budgeted(
    path: &Path,
    stroke: &Stroke,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    if !CapShape::is_head(stroke.cap) || !stroke.weight.is_finite() || stroke.weight <= 0.0 {
        return Ok(None);
    }
    let ends = line_ends(path, stroke.weight, |_| [stroke.cap; 2]);
    let endpoint_count = ends.iter().flatten().count() * 2;
    if endpoint_count == 0 {
        return Ok(None);
    }
    let est_bytes = endpoint_count
        .checked_mul(4)
        .and_then(|n| n.checked_mul(STROKE_PLAIN_SEGMENT_EST_BYTES))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    let raw_res = budget.try_reserve(est_bytes)?;
    let mut pb = PathBuilder::new();
    for end in ends.iter().flatten().flatten() {
        push_cap(&mut pb, stroke.cap, end, stroke, res_scale, budget)?;
    }
    Ok(pb.finish().map(|path| (path, raw_res)))
}

/// The stroke of a centre line as Figma draws it, without dashes and arrows.
pub(crate) fn build_skia_stroke(stroke: &Stroke) -> SkiaStroke {
    let line_cap = match stroke.cap {
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
        _ => LineCap::Butt,
    };
    let line_join = match stroke.join {
        crate::ir::StrokeJoin::Miter => LineJoin::Miter,
        crate::ir::StrokeJoin::Bevel => LineJoin::Bevel,
        crate::ir::StrokeJoin::Round => LineJoin::Round,
    };
    SkiaStroke {
        width: stroke.weight.max(0.0),
        miter_limit: stroke.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash: None,
    }
}
