use tiny_skia::{LineCap, LineJoin, Path, Stroke as SkiaStroke, StrokeDash};

use super::rounded_ring::{build_per_side_stroke_path, is_round};
use super::{is_rect_like_kind, per_side_weights};
use crate::ir::{CornerRadii, NodeKind, NodeRecord, Stroke, StrokeAlign, StrokeCap, StrokeJoin};
use crate::raster::display_list::{PathFillRule, StrokeSpec};
use crate::raster::geometry::circle_radius;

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

/// The area of a stroke whose sides differ in weight, itself `None` for a box without a size.
pub(crate) fn per_side_stroke(
    node: &NodeRecord,
    stroke: &Stroke,
    [w, h]: [f32; 2],
) -> Option<Option<(Path, PathFillRule)>> {
    let weights = per_side_weights(node, stroke)?;
    let (radii, smoothing) = (node.corner_radii, node.corner_smoothing);
    let area = build_per_side_stroke_path(w, h, radii, smoothing, weights, stroke.align);
    Some(area)
}

pub(crate) fn build_skia_stroke_from_spec(spec: &StrokeSpec, width: f32) -> SkiaStroke {
    use StrokeCap as C;
    use StrokeJoin as J;
    let line_cap = match spec.cap {
        C::None | C::LineArrow | C::TriangleArrow => LineCap::Butt,
        C::Round => LineCap::Round,
        C::Square => LineCap::Square,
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
