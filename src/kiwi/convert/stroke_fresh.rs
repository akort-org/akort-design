//! One freshness check for stored `strokeGeometry` outlines, shared by rendering and `.fig` export.

use crate::error::DesignResult;
use crate::ir::{NodeKind, NodeRecord, PreservedFigData, StrokeLook, WireGuid};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::stream::WireStoreReader;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::geometry::corner_radii_from_kiwi;
use super::stroke_looks;
use super::utf::{
    stroke_align_from_wire, stroke_cap_from_wire, stroke_join_from_wire, vector_from_kiwi,
};

fn approx_f32(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-3
}

fn stroke_looks_match(raw_nc: &KiwiValue, node: &NodeRecord) -> bool {
    let (raw_look, _) = stroke_looks::from_kiwi(raw_nc);
    stroke_looks_approx_eq(raw_look.as_deref(), node.stroke_look.as_deref())
}

pub(crate) fn stroke_looks_approx_eq(a: Option<&StrokeLook>, b: Option<&StrokeLook>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => looks_approx_eq(a, b),
        (Some(a), None) => a.is_empty(),
        (None, Some(b)) => b.is_empty(),
    }
}

fn looks_approx_eq(a: &StrokeLook, b: &StrokeLook) -> bool {
    if a.width_points.len() != b.width_points.len() {
        return false;
    }
    let widths_ok = a.width_points.iter().zip(&b.width_points).all(|(x, y)| {
        approx_f32(x.position, y.position)
            && approx_f32(x.ascent, y.ascent)
            && approx_f32(x.descent, y.descent)
            && x.segment == y.segment
    });
    let dyn_ok = match (a.dynamic, b.dynamic) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            approx_f32(x.frequency, y.frequency)
                && approx_f32(x.wiggle, y.wiggle)
                && approx_f32(x.smoothen, y.smoothen)
        }
        _ => false,
    };
    widths_ok && dyn_ok
}

fn strokes_match_wire(raw_nc: &KiwiValue, node: &NodeRecord) -> (bool, bool) {
    let f32_or = |key: &str, default: f32| {
        raw_nc
            .field(key)
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    };
    let raw_weight = f32_or("strokeWeight", 1.0);
    let raw_align = stroke_align_from_wire(raw_nc.field("strokeAlign").and_then(KiwiValue::as_str));
    let raw_cap = stroke_cap_from_wire(raw_nc.field("strokeCap").and_then(KiwiValue::as_str));
    let raw_join = stroke_join_from_wire(raw_nc.field("strokeJoin").and_then(KiwiValue::as_str));
    let raw_miter = f32_or("miterLimit", 4.0);
    let raw_dash: Vec<f32> = raw_nc
        .field("dashPattern")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .collect()
        })
        .unwrap_or_default();

    let mut has_active = false;
    for stroke in &node.strokes {
        if stroke.paint.visible && stroke.paint.opacity.is_finite() && stroke.paint.opacity > 0.0 {
            has_active = true;
        }
        if !approx_f32(stroke.weight, raw_weight)
            || stroke.align != raw_align
            || stroke.cap != raw_cap
            || stroke.join != raw_join
            || !approx_f32(stroke.miter_limit, raw_miter)
            || stroke.dash_pattern.len() != raw_dash.len()
            || !stroke
                .dash_pattern
                .iter()
                .zip(raw_dash.iter())
                .all(|(&a, &b)| approx_f32(a, b))
        {
            return (false, false);
        }
    }
    (true, has_active)
}

/// Whether the stored `strokeGeometry` of `raw_nc` is still current for `node` at `(w, h)`.
pub(super) fn raw_nc_matches_stored_stroke_geometry(
    raw_nc: &KiwiValue,
    node: &NodeRecord,
    w: f32,
    h: f32,
) -> bool {
    let raw_type = raw_nc.field("type").and_then(KiwiValue::as_str);
    let f32_or = |key: &str, default: f32| {
        raw_nc
            .field(key)
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    };

    if node.kind == NodeKind::Vector {
        if raw_type != Some("VECTOR") {
            return false;
        }
        if let Some((raw_w, raw_h)) = raw_nc.field("size").and_then(vector_from_kiwi)
            && (!approx_f32(raw_w, w) || !approx_f32(raw_h, h))
        {
            return false;
        }
        if !stroke_looks_match(raw_nc, node)
            || !approx_f32(f32_or("cornerRadius", 0.0), node.corner_radii.top_left)
        {
            return false;
        }
        if node.strokes.is_empty() {
            let raw_has_strokes = raw_nc
                .field("strokePaints")
                .and_then(KiwiValue::as_array)
                .is_some_and(|a| !a.is_empty());
            return !raw_has_strokes;
        }
        let (all_match, _) = strokes_match_wire(raw_nc, node);
        return all_match;
    }

    let kind_matches = match node.kind {
        NodeKind::Ellipse => raw_type == Some("ELLIPSE"),
        NodeKind::Line => raw_type == Some("LINE"),
        NodeKind::Polygon => raw_type == Some("REGULAR_POLYGON"),
        NodeKind::Star => raw_type == Some("STAR"),
        NodeKind::Frame
        | NodeKind::Section
        | NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Image => matches!(
            raw_type,
            Some("FRAME" | "SECTION" | "RECTANGLE" | "ROUNDED_RECTANGLE" | "SYMBOL" | "INSTANCE")
                | None
        ),
        _ => false,
    };
    let Some((raw_w, raw_h)) = raw_nc.field("size").and_then(vector_from_kiwi) else {
        return false;
    };
    if !kind_matches || !approx_f32(raw_w, w) || !approx_f32(raw_h, h) {
        return false;
    }

    let raw_radii = corner_radii_from_kiwi(raw_nc);
    let radii = node.corner_radii;
    if !approx_f32(raw_radii.top_left, radii.top_left)
        || !approx_f32(raw_radii.top_right, radii.top_right)
        || !approx_f32(raw_radii.bottom_right, radii.bottom_right)
        || !approx_f32(raw_radii.bottom_left, radii.bottom_left)
        || !approx_f32(f32_or("cornerSmoothing", 0.0), node.corner_smoothing)
        || !stroke_looks_match(raw_nc, node)
    {
        return false;
    }

    match node.kind {
        NodeKind::Ellipse => {
            let (rs, re, ri) =
                raw_nc
                    .field("arcData")
                    .map_or((0.0, std::f32::consts::TAU, 0.0), |ad| {
                        (
                            ad.field("startingAngle")
                                .and_then(KiwiValue::as_f32)
                                .unwrap_or(0.0),
                            ad.field("endingAngle")
                                .and_then(KiwiValue::as_f32)
                                .unwrap_or(std::f32::consts::TAU),
                            ad.field("innerRadius")
                                .and_then(KiwiValue::as_f32)
                                .unwrap_or(0.0),
                        )
                    });
            let (ns, ne, ni) = node
                .ellipse_arc
                .map_or((0.0, std::f32::consts::TAU, 0.0), |a| {
                    (a.start_angle, a.end_angle, a.inner_radius)
                });
            if !approx_f32(rs, ns) || !approx_f32(re, ne) || !approx_f32(ri, ni) {
                return false;
            }
        }
        NodeKind::Polygon => {
            if raw_nc.field("count").and_then(KiwiValue::as_u32) != node.polygon_sides {
                return false;
            }
        }
        NodeKind::Star => {
            let raw_inner = raw_nc
                .field("starInnerScale")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite());
            let inner_ok = match (raw_inner, node.star_inner_radius) {
                (None, None) => true,
                (Some(a), Some(b)) => approx_f32(a, b),
                _ => false,
            };
            if raw_nc.field("count").and_then(KiwiValue::as_u32) != node.polygon_sides || !inner_ok
            {
                return false;
            }
        }
        _ => {}
    }

    let raw_indep_weights = raw_nc
        .field("borderStrokeWeightsIndependent")
        .and_then(KiwiValue::as_bool)
        == Some(true);
    let weights_ok = match (raw_indep_weights, node.stroke_weights) {
        (false, None) => true,
        (true, Some(b)) => {
            let raw_bw = |k: &str| raw_nc.field(k).and_then(KiwiValue::as_f32).unwrap_or(0.0);
            approx_f32(raw_bw("borderTopWeight"), b.top)
                && approx_f32(raw_bw("borderRightWeight"), b.right)
                && approx_f32(raw_bw("borderBottomWeight"), b.bottom)
                && approx_f32(raw_bw("borderLeftWeight"), b.left)
        }
        _ => false,
    };
    if !weights_ok {
        return false;
    }

    let (all_match, has_active) = strokes_match_wire(raw_nc, node);
    all_match && has_active
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stored_stroke_matches_wire_with_reader(
    reader: &WireStoreReader,
    schema: &KiwiSchema,
    preserved: &PreservedFigData,
    guid: WireGuid,
    node: &NodeRecord,
    w: f32,
    h: f32,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    let Some((raw_nc, _nc_res)) =
        reader.decode_primary_node_change(schema, &preserved.wire_store, guid, budget, limits)?
    else {
        return Ok(false);
    };
    Ok(raw_nc_matches_stored_stroke_geometry(&raw_nc, node, w, h))
}
