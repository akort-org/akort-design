//! Strokes of an SVG icon that are at most one canvas pixel wide, drawn as faded lines of one pixel.

use tiny_skia::{LineJoin, PathStroker, Transform};

use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{PathData, StrokeSpec, build_skia_stroke_from_spec};
use crate::raster::paint::{dash_and_stroke_budgeted, dash_path_budgeted};

/// What a stroke of at most one pixel covers of a line of one pixel; `None` for wider ones.
pub(crate) fn hairline_coverage(width: f32, canvas: Transform) -> Option<f32> {
    if !width.is_finite() || width < 0.0 {
        return None;
    }
    if width == 0.0 {
        return Some(1.0);
    }
    let length = |x: f32, y: f32| {
        let (x, y) = ((x * width).abs(), (y * width).abs());
        x.max(y) + x.min(y) * 0.5
    };
    let (across, down) = (length(canvas.sx, canvas.ky), length(canvas.kx, canvas.sy));
    (across <= 1.0 && down <= 1.0).then_some((across + down) * 0.5)
}

/// Opacity of the line, in steps of 1/256 as resvg has it, which fades only source-over lines.
pub(crate) fn hairline_opacity(coverage: f32, mode: BlendMode) -> f32 {
    if coverage >= 1.0 || !matches!(mode, BlendMode::PassThrough | BlendMode::Normal) {
        return 1.0;
    }
    let alpha = (255 * (coverage * 256.0) as i32) >> 8;
    alpha as f32 / 255.0
}

/// Outline of a line one pixel wide, already in canvas pixels and dashed.
pub(crate) fn hairline_outline(
    base: &PathData,
    spec: &StrokeSpec,
    canvas: Transform,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(PathData, MemoryReservation)>> {
    let Some(path) = base.to_tiny_skia_path() else {
        return Ok(None);
    };
    let mut stroke = build_skia_stroke_from_spec(spec, 1.0);
    // Hairlines have no joins, and a miter would add spikes.
    stroke.line_join = LineJoin::Bevel;
    let (path, _dash_res) = match stroke.dash.take() {
        Some(dash) => {
            let scale = PathStroker::compute_resolution_scale(&canvas);
            let dashed = dash_path_budgeted(&path, &spec.dash_pattern, &dash, scale, budget)?;
            let Some((dashed, res, _)) = dashed else {
                return Ok(None);
            };
            (dashed, Some(res))
        }
        None => (path, None),
    };
    let Some(path) = path.transform(canvas) else {
        return Ok(None);
    };
    let outline = dash_and_stroke_budgeted(&path, &[], &mut stroke, 1.0, budget)?;
    Ok(outline.map(|(outline, res)| (PathData::from_tiny_skia_path(&outline), res)))
}
