//! Shared freshness check and centerline resolver for vector strokes (render and `.fig` export).

use tiny_skia::{Path, PathBuilder, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{NodeKind, NodeRecord, PreservedFigData, Stroke, StrokeLook, VectorData, WireGuid};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::stream::WireStoreReader;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::display_list::record_strokes::all_subpaths_closed;
use crate::raster::paint::node_has_active_wavering;
use crate::raster::vector_outline::{
    mixes_caps_or_joins, path_text, resized_outline, rounded, straddling, stroke_with_vertex_styles,
};
use crate::raster::{build_vector_path_checked, size_is_resized};

use super::geometry::{
    DecodedVectorNetwork, corner_radii_from_kiwi, decode_vector_network_blob_with_budget,
};
use super::path_encode::parse_svg_path_strict;
use super::stroke_looks;
use super::utf::{
    stroke_align_from_wire, stroke_cap_from_wire, stroke_join_from_wire, vector_from_kiwi,
};
use super::vertex_styles::vertices_at_size;

pub(crate) fn same_f32(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && a == b
}

fn stroke_looks_match(raw_nc: &KiwiValue, node: &NodeRecord) -> bool {
    let (raw_look, _) = stroke_looks::from_kiwi(raw_nc);
    stroke_looks_equal(raw_look.as_deref(), node.stroke_look.as_deref())
}

pub(crate) fn stroke_looks_equal(a: Option<&StrokeLook>, b: Option<&StrokeLook>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => looks_equal(a, b),
        (Some(a), None) => a.is_empty(),
        (None, Some(b)) => b.is_empty(),
    }
}

fn looks_equal(a: &StrokeLook, b: &StrokeLook) -> bool {
    if a.width_points.len() != b.width_points.len() {
        return false;
    }
    let widths_ok = a.width_points.iter().zip(&b.width_points).all(|(x, y)| {
        same_f32(x.position, y.position)
            && same_f32(x.ascent, y.ascent)
            && same_f32(x.descent, y.descent)
            && x.segment == y.segment
    });
    let dyn_ok = match (a.dynamic, b.dynamic) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            same_f32(x.frequency, y.frequency)
                && same_f32(x.wiggle, y.wiggle)
                && same_f32(x.smoothen, y.smoothen)
        }
        _ => false,
    };
    widths_ok && dyn_ok && a.stroke_seed == b.stroke_seed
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
        if !same_f32(stroke.weight, raw_weight)
            || stroke.align != raw_align
            || stroke.cap != raw_cap
            || stroke.join != raw_join
            || !same_f32(stroke.miter_limit, raw_miter)
            || stroke.dash_pattern.len() != raw_dash.len()
            || !stroke
                .dash_pattern
                .iter()
                .zip(raw_dash.iter())
                .all(|(&a, &b)| same_f32(a, b))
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
            && size_is_resized(raw_w, raw_h, w, h)
        {
            return false;
        }
        if !stroke_looks_match(raw_nc, node)
            || !same_f32(f32_or("cornerRadius", 0.0), node.corner_radii.top_left)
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
    if !kind_matches || size_is_resized(raw_w, raw_h, w, h) {
        return false;
    }

    let raw_radii = corner_radii_from_kiwi(raw_nc);
    let radii = node.corner_radii;
    if !same_f32(raw_radii.top_left, radii.top_left)
        || !same_f32(raw_radii.top_right, radii.top_right)
        || !same_f32(raw_radii.bottom_right, radii.bottom_right)
        || !same_f32(raw_radii.bottom_left, radii.bottom_left)
        || !same_f32(f32_or("cornerSmoothing", 0.0), node.corner_smoothing)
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
            if !same_f32(rs, ns) || !same_f32(re, ne) || !same_f32(ri, ni) {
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
                (Some(a), Some(b)) => same_f32(a, b),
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
            same_f32(raw_bw("borderTopWeight"), b.top)
                && same_f32(raw_bw("borderRightWeight"), b.right)
                && same_f32(raw_bw("borderBottomWeight"), b.bottom)
                && same_f32(raw_bw("borderLeftWeight"), b.left)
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

/// Centerline commands from a decoded network; prefers `stroke_paths` so open branches stay included.
pub(crate) fn network_centerline(net: DecodedVectorNetwork) -> Vec<String> {
    if net.stroke_paths.is_empty() {
        net.fill_regions.into_iter().map(|(_, p)| p).collect()
    } else {
        net.stroke_paths
    }
}

/// Result of resolving a vector's stroke centerline (or pre-styled stroke area) at `(w, h)`.
pub(crate) enum VectorStrokePlan {
    Lines {
        cmds: Vec<String>,
        paths: Vec<Option<Path>>,
    },
    VertexStyledArea(Path),
}

pub(crate) struct VectorCenterlineOutcome {
    pub(crate) plan: Option<VectorStrokePlan>,
    pub(crate) closed: bool,
    pub(crate) truncated: bool,
    pub(crate) diagnostics: Vec<(&'static str, String)>,
}

fn push_vertex_style_look_diagnostics(
    node: &NodeRecord,
    diagnostics: &mut Vec<(&'static str, String)>,
) {
    if node
        .stroke_look
        .as_deref()
        .is_some_and(StrokeLook::has_variable_width)
    {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the changing width of this stroke is ignored with per-vertex caps or joins; it is an even line"
                .to_owned(),
        ));
    }
    if node_has_active_wavering(node) {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the wavering of this stroke is ignored with per-vertex caps or joins; it is an even line"
                .to_owned(),
        ));
    }
}

fn all_paths_closed(paths: &[Option<Path>]) -> bool {
    !paths.is_empty()
        && paths
            .iter()
            .all(|p| p.as_ref().is_some_and(all_subpaths_closed))
}

fn parse_centerline_paths(
    cmds: &[String],
    strict: bool,
) -> DesignResult<(Vec<Option<Path>>, bool)> {
    if strict {
        let paths = cmds
            .iter()
            .map(|c| parse_svg_path_strict(c))
            .collect::<DesignResult<Vec<_>>>()?;
        Ok((paths, false))
    } else {
        let mut paths = Vec::with_capacity(cmds.len());
        let mut truncated = false;
        for cmd in cmds {
            let (p, t) = build_vector_path_checked(std::slice::from_ref(cmd));
            truncated |= t;
            paths.push(p);
        }
        Ok((paths, truncated))
    }
}

/// Resolves the stroke centerline for `node` at `(w, h)`, shared by rendering and `.fig` export.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_vector_stroke_centerline(
    node: &NodeRecord,
    vd: &VectorData,
    stroke: Option<&Stroke>,
    raw_nc: Option<&KiwiValue>,
    net_blob: Option<&[u8]>,
    (w, h): (f32, f32),
    scale_fallback: (f32, f32),
    strict_paths: bool,
    budget: &RequestMemoryBudget,
) -> DesignResult<VectorCenterlineOutcome> {
    let mut diagnostics = Vec::new();
    let node_rad = if node.corner_radii.top_left.is_finite() {
        node.corner_radii.top_left
    } else {
        0.0
    };

    if let Some(blob) = net_blob {
        let (mut sx, mut sy) = scale_fallback;
        if let Some(norm) = raw_nc
            .and_then(|nc| nc.field("vectorData"))
            .and_then(|v| v.field("normalizedSize"))
        {
            let axis = |k, dim: f32, cur: f32| match norm.field(k).and_then(KiwiValue::as_f32) {
                Some(n) if n.is_finite() && n > 0.0 && dim > 0.0 && (dim / n).is_finite() => {
                    dim / n
                }
                _ => cur,
            };
            (sx, sy) = (axis("x", w, sx), axis("y", h, sy));
        }
        let Some(net) = decode_vector_network_blob_with_budget(blob, sx, sy, budget)? else {
            return Ok(VectorCenterlineOutcome {
                plan: None,
                closed: false,
                truncated: false,
                diagnostics,
            });
        };
        let raw_cmds = network_centerline(net);
        let (raw_paths, truncated) = parse_centerline_paths(&raw_cmds, false)?;
        let closed = all_paths_closed(&raw_paths);
        if raw_paths.iter().all(Option::is_none) {
            return Ok(VectorCenterlineOutcome {
                plan: None,
                closed,
                truncated,
                diagnostics,
            });
        }

        let mut vertices = match raw_nc {
            Some(raw) => {
                let found = vertices_at_size(raw, blob, [w, h], &node.id, budget)?;
                (!found.outline.is_empty()).then_some(found)
            }
            None => None,
        };
        if vertices.is_none() && node_rad > 0.0 {
            vertices = Some(VectorData {
                outline: raw_cmds.clone(),
                ..VectorData::default()
            });
        }
        if let Some(vertices) = vertices {
            if let Some(s) = stroke.filter(|s| mixes_caps_or_joins(&vertices, s)) {
                push_vertex_style_look_diagnostics(node, &mut diagnostics);
                let styled = straddling(s, closed);
                match stroke_with_vertex_styles(node, &vertices, &styled, None, budget) {
                    Ok(Some(area)) => {
                        return Ok(VectorCenterlineOutcome {
                            plan: Some(VectorStrokePlan::VertexStyledArea(area)),
                            closed,
                            truncated,
                            diagnostics,
                        });
                    }
                    Ok(None) => {}
                    Err(e @ DesignError::LimitExceeded { .. }) => return Err(e),
                    Err(e) => diagnostics.push((
                        "VectorRadiusIgnored",
                        format!(
                            "the stroke of this resized vector ignores its single vertices: {e}"
                        ),
                    )),
                }
            } else {
                let own = NodeRecord {
                    vector: Some(vertices),
                    ..node.clone()
                };
                match resized_outline(&own, Transform::identity()) {
                    Ok(Some(rounded_path)) => {
                        let cmds = vec![path_text(&rounded_path)];
                        let closed = all_subpaths_closed(&rounded_path);
                        return Ok(VectorCenterlineOutcome {
                            plan: Some(VectorStrokePlan::Lines {
                                cmds,
                                paths: vec![Some(rounded_path)],
                            }),
                            closed,
                            truncated,
                            diagnostics,
                        });
                    }
                    Ok(None) => {}
                    Err(e @ DesignError::LimitExceeded { .. }) => return Err(e),
                    Err(e) => diagnostics.push((
                        "VectorRadiusIgnored",
                        format!(
                            "the stroke of this resized vector ignores its single vertices: {e}"
                        ),
                    )),
                }
            }
        }

        return Ok(VectorCenterlineOutcome {
            plan: Some(VectorStrokePlan::Lines {
                cmds: raw_cmds,
                paths: raw_paths,
            }),
            closed,
            truncated,
            diagnostics,
        });
    }

    // No active preserved network: authored vector or imported vector whose outline was edited.
    let cmds = if !vd.stroke_path_commands.is_empty() {
        vd.stroke_path_commands.clone()
    } else if raw_nc.is_some() && !vd.outline.is_empty() {
        match rounded(vd, &vd.outline, node_rad) {
            Ok(r) => r,
            Err(e @ DesignError::LimitExceeded { .. }) => return Err(e),
            Err(e) => {
                diagnostics.push((
                    "VectorRadiusIgnored",
                    format!("the stroke of this vector ignores its vertex radii: {e}"),
                ));
                vd.outline.clone()
            }
        }
    } else if !vd.path_commands.is_empty() {
        vd.path_commands.clone()
    } else if !vd.outline.is_empty() {
        match rounded(vd, &vd.outline, node_rad) {
            Ok(r) => r,
            Err(e @ DesignError::LimitExceeded { .. }) => return Err(e),
            Err(e) => {
                diagnostics.push((
                    "VectorRadiusIgnored",
                    format!("the stroke of this vector ignores its vertex radii: {e}"),
                ));
                vd.outline.clone()
            }
        }
    } else {
        Vec::new()
    };

    if cmds.is_empty() {
        return Ok(VectorCenterlineOutcome {
            plan: None,
            closed: false,
            truncated: false,
            diagnostics,
        });
    }

    let (paths, truncated) = parse_centerline_paths(&cmds, strict_paths)?;
    let closed = all_paths_closed(&paths);
    if let Some(s) = stroke.filter(|s| mixes_caps_or_joins(vd, s)) {
        push_vertex_style_look_diagnostics(node, &mut diagnostics);
        let styled = straddling(s, closed);
        if let Some(area) = stroke_with_vertex_styles(node, vd, &styled, None, budget)? {
            return Ok(VectorCenterlineOutcome {
                plan: Some(VectorStrokePlan::VertexStyledArea(area)),
                closed,
                truncated,
                diagnostics,
            });
        }
    }

    Ok(VectorCenterlineOutcome {
        plan: Some(VectorStrokePlan::Lines { cmds, paths }),
        closed,
        truncated,
        diagnostics,
    })
}

/// Combines non-empty parsed centerline paths into a single `Path`.
pub(crate) fn join_centerline_paths(paths: &[Option<Path>]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let mut any = false;
    for path in paths.iter().flatten() {
        pb.push_path(path);
        any = true;
    }
    any.then(|| pb.finish()).flatten()
}
