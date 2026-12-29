use tiny_skia::{LineCap, LineJoin, Path, Stroke as SkiaStroke, StrokeDash};

use super::rounded_ring::{build_per_side_stroke_path, is_round};
use super::{is_rect_like_kind, per_side_weights};
use crate::error::DesignResult;
use crate::ir::{
    CornerRadii, NodeKind, NodeRecord, Stroke, StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::corner_radii::stays_smooth;
use crate::raster::display_list::{PathFillRule, StrokeSpec};
use crate::raster::geometry::circle_radius;
use crate::raster::side_strokes::SideStrokes;

/// How `stroke` runs along the outline of `node`, whose sides are equally wide.
pub(crate) fn stroke_spec(
    node: &NodeRecord,
    stroke: &Stroke,
    [w, h]: [f32; 2],
    force_open_shape: bool,
) -> StrokeSpec {
    use StrokeAlign as A;
    let open_shape = force_open_shape || node.kind == NodeKind::Line;
    let align = if open_shape { A::Center } else { stroke.align };
    let dashed = !stroke.dash_pattern.is_empty();
    let takes_ring = !dashed && is_rect_like_kind(node.kind) && is_round([w, h], node.corner_radii);
    let ring = match circle_radius(node, w, h).filter(|_| !dashed) {
        Some(radius) => Some((CornerRadii::uniform(radius), 0.0)),
        None => takes_ring.then_some((node.corner_radii, node.corner_smoothing)),
    };
    StrokeSpec {
        weight: stroke.weight,
        align,
        cap: stroke.cap,
        join: stroke.join,
        miter_limit: stroke.miter_limit,
        dash_pattern: stroke.dash_pattern.clone(),
        dash_offset: 0.0,
        ring,
        open_shape,
        svg_hairline_compat: false,
    }
}

/// The area of a stroke whose sides differ in weight.
pub(crate) struct SideArea {
    pub(crate) path: Path,
    pub(crate) fill_rule: PathFillRule,
    /// Why the area is only an approximation.
    pub(crate) problem: Option<&'static str>,
}

/// `None` for a stroke with one weight, and `Some(None)` where the sides cover nothing.
pub(crate) fn per_side_stroke(
    node: &NodeRecord,
    stroke: &Stroke,
    [w, h]: [f32; 2],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Option<SideArea>>> {
    let Some(weights) = per_side_weights(node, stroke) else {
        return Ok(None);
    };
    let (radii, smoothing) = (node.corner_radii, node.corner_smoothing);
    let ring = |problem| {
        let ring = build_per_side_stroke_path(w, h, radii, smoothing, weights, stroke.align);
        ring.map(|(path, fill_rule)| SideArea {
            path,
            fill_rule,
            problem,
        })
    };
    let StrokeWeights {
        top,
        right,
        bottom,
        left,
    } = weights;
    let is_even = [right, bottom, left].iter().all(|side| *side == top);
    let is_dashed = !stroke.dash_pattern.is_empty();
    // Without an arc or a dash the lines of the sides are just this ring.
    if !is_dashed && (is_even || !is_round([w, h], radii)) {
        return Ok(Some(ring(None)));
    }
    // Figma lets the ring taper along the corners where their radii differ, as in the oracle's cell w-mixed.
    if is_round([w, h], radii) && radii != CornerRadii::uniform(radii.top_left) {
        let problem = if is_dashed {
            Some("no export has shown dashed sides with corners of different radii")
        } else {
            stays_smooth([w, h], radii, smoothing).then_some("its corners are smoothed")
        };
        return Ok(Some(ring(problem)));
    }
    // Rectangles draw centred sides as straight bars, as in the oracle's cells w3-*-center-r24; a frame was never seen.
    let is_shown =
        !is_dashed && matches!(node.kind, NodeKind::Rectangle | NodeKind::RoundedRectangle);
    if stroke.align == StrokeAlign::Center && is_round([w, h], radii) && !is_shown {
        let problem =
            "no export has shown such centred sides of different weights on round corners";
        return Ok(Some(ring(Some(problem))));
    }
    let sides = SideStrokes {
        size: [w, h],
        radii,
        smoothing,
        weights,
        align: stroke.align,
        dashes: &stroke.dash_pattern,
    };
    Ok(Some(match sides.area(budget)? {
        Ok(area) => area.map(|path| SideArea {
            path,
            fill_rule: PathFillRule::NonZero,
            problem: None,
        }),
        Err(problem) => ring(Some(problem)),
    }))
}

pub(crate) fn build_skia_stroke_from_spec(spec: &StrokeSpec, width: f32) -> SkiaStroke {
    use StrokeCap as C;
    use StrokeJoin as J;
    let line_cap = match spec.cap {
        C::Round => LineCap::Round,
        C::Square => LineCap::Square,
        _ => LineCap::Butt,
    };
    let line_join = match spec.join {
        J::Miter => LineJoin::Miter,
        J::Bevel => LineJoin::Bevel,
        J::Round => LineJoin::Round,
    };
    let pat = &spec.dash_pattern;
    let dash = (spec.svg_hairline_compat && !pat.is_empty()).then(|| {
        let mut arr: Vec<_> = pat
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if arr.len() & 1 == 1 {
            arr.extend_from_within(..);
        }
        let d = spec.dash_offset;
        StrokeDash::new(arr, if d.is_finite() { d } else { 0.0 })
    });
    SkiaStroke {
        width: width.max(0.0),
        miter_limit: spec.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash: dash.flatten(),
    }
}
