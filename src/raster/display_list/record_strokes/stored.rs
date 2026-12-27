//! Freshness and wire-GUID helpers for stored stroke outlines.

use crate::ir::{
    NodeId, NodeRecord, PreservedFigData, Stroke, StrokeAlign, StrokeCap, StrokeJoin,
    UnpaintedStrokeStyle, WireGuid,
};
use crate::kiwi::convert::{same_f32, stroke_looks_equal};
use crate::raster::corner_radii::radii_arr;

pub(super) fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-3
}

fn all_same(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&a, &b)| same_f32(a, b))
}

/// What shapes a stroke outline, whatever paints it.
type StrokeGeometry<'a> = ((StrokeAlign, StrokeCap, StrokeJoin), [f32; 2], &'a [f32]);

fn stroke_geometry(s: &Stroke) -> StrokeGeometry<'_> {
    let sizes = [s.weight, s.miter_limit];
    ((s.align, s.cap, s.join), sizes, s.dash_pattern.as_slice())
}

fn unpainted_geometry(s: &UnpaintedStrokeStyle) -> StrokeGeometry<'_> {
    let sizes = [s.weight, s.miter_limit];
    ((s.align, s.cap, s.join), sizes, s.dash_pattern.as_slice())
}

/// Whether the outline in the file, made for `stored`, fits `node`; see `raw_nc_matches_stored_stroke_geometry`.
pub(super) fn stored_outline_is_current(node: &NodeRecord, stored: &NodeRecord) -> bool {
    let sides = |n: &NodeRecord| n.stroke_weights.map(|s| [s.top, s.right, s.bottom, s.left]);
    let sides_match = match (sides(node), sides(stored)) {
        (Some(a), Some(b)) => all_same(&a, &b),
        (a, b) => a.is_none() && b.is_none(),
    };
    let star_match = match (node.star_inner_radius, stored.star_inner_radius) {
        (Some(a), Some(b)) => same_f32(a, b),
        (a, b) => a.is_none() && b.is_none(),
    };
    let arc = |n: &NodeRecord| {
        n.ellipse_arc
            .map_or([0.0, std::f32::consts::TAU, 0.0], |a| {
                [a.start_angle, a.end_angle, a.inner_radius]
            })
    };
    let scalars = |n: &NodeRecord| [n.width, n.height, n.corner_smoothing];
    let blobs_match = match (&node.vector, &stored.vector) {
        (Some(a), Some(b)) => a.stroke_geometry_blobs == b.stroke_geometry_blobs,
        _ => false,
    };
    let unpainted = stored.unpainted_stroke_style.as_deref();
    let stored_stroke = stored
        .strokes
        .first()
        .map(stroke_geometry)
        .or_else(|| unpainted.map(unpainted_geometry));
    // The file has one stroke geometry per node, so an override may change the number of paints.
    let strokes_match = stored_stroke.is_some_and(|(kinds, sizes, dashes)| {
        node.strokes
            .iter()
            .map(stroke_geometry)
            .all(|(k, s, d)| k == kinds && all_same(&s, &sizes) && all_same(d, dashes))
    });
    node.kind == stored.kind
        && strokes_match
        && sides_match
        && star_match
        && node.polygon_sides == stored.polygon_sides
        && all_same(&scalars(node), &scalars(stored))
        && all_same(
            &radii_arr(node.corner_radii),
            &radii_arr(stored.corner_radii),
        )
        && all_same(&arc(node), &arc(stored))
        && stroke_looks_equal(node.stroke_look.as_deref(), stored.stroke_look.as_deref())
        && blobs_match
}

/// The GUID of the record `node` was made from, which a render-only import may have dropped.
pub(super) fn wire_guid_of(
    preserved: &PreservedFigData,
    node: &NodeRecord,
    source_id: Option<&NodeId>,
) -> Option<WireGuid> {
    node.wire_guid
        .or_else(|| preserved.source_to_wire.get(&node.id).copied())
        .or_else(|| source_id.and_then(|sid| preserved.source_to_wire.get(sid).copied()))
}

pub(super) fn resolve_wire_guid(
    preserved: &PreservedFigData,
    node: &NodeRecord,
    source_id: Option<&NodeId>,
) -> Option<WireGuid> {
    wire_guid_of(preserved, node, source_id).filter(|g| preserved.has_wire_node(*g))
}
