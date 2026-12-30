//! Vector geometry of one exported node: `vectorData`, `fillGeometry` and `strokeGeometry`.

use std::collections::BTreeMap;

use tiny_skia::{Path, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CapabilityDiagnostic, DiagnosticList, ImportDiagnostics, NodeKind, NodeRecord, Stroke,
    VectorData,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::record_strokes::all_subpaths_closed;
use crate::raster::paint::{StrokeLookResult, stroke_look_outline};
use crate::raster::vector_outline::straddling;

use super::super::blob_table::{BlobBytesLookup, BlobTable, is_finite_vector};
use super::super::geometry::{encode_commands_blob, expand_stroke_centerline_to_commands_blob};
use super::super::icon_outline;
use super::super::path_encode::{
    encode_vector_network_blob, parse_svg_path_strict, push_path_segments,
};
use super::super::raw_match::match_preserved_stroke_geometry;
use super::super::stroke_fresh::{
    VectorStrokePlan, raw_nc_matches_stored_stroke_geometry, resolve_vector_stroke_centerline,
};
use super::super::utf::{vector_from_kiwi, vector_to_kiwi};
use super::super::vertex_styles;
use super::{ins, kv};

/// Winding rules of a node's paths: one per path, else the node's own, else `NONZERO`.
#[derive(Clone, Copy)]
struct Windings<'a> {
    rules: &'a [String],
    default: &'static str,
}

impl Windings<'_> {
    fn rule(self, i: usize) -> &'static str {
        self.rules
            .get(i)
            .and_then(|w| norm_winding(w))
            .unwrap_or(self.default)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export_node_vector_geometry(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    vd: &VectorData,
    raw_nc: Option<&KiwiValue>,
    out_sz: (f32, f32),
    budget: &RequestMemoryBudget,
    blobs: &mut BlobTable<'_>,
    diagnostics: &mut DiagnosticList,
) -> DesignResult<()> {
    let settled;
    let vd = if vd.blob_numbers().all(|number| blobs.holds(number)) {
        vd
    } else {
        let mut own = vd.clone();
        own.settle_blobs(|number| blobs.holds(number).then_some(number))
            .map_err(|missing| {
                DesignError::Codec(format!("node `{}` ({}): {missing}", node.name, node.id))
            })?;
        settled = own;
        &settled
    };
    let keep_net = !vd.fill_geometry_blobs.is_empty()
        || !vd.stroke_geometry_blobs.is_empty()
        || (vd.path_commands.is_empty()
            && vd.stroke_path_commands.is_empty()
            && vd.baked_stroke_paths.is_empty());
    let raw_data = raw_nc.and_then(|raw| raw.field("vectorData"));
    let mut kept_net = vd.network_blob_index.filter(|_| keep_net);
    if let Some(net_idx) = kept_net
        && !vd.outline.is_empty()
        && !states_the_same_vertices(node, vd, raw_nc, net_idx, budget, blobs)?
    {
        kept_net = None;
    }
    if let Some(net_idx) = kept_net {
        let size = raw_data
            .and_then(|data| data.field("normalizedSize"))
            .and_then(vector_from_kiwi)
            .filter(is_finite_vector)
            .unwrap_or(out_sz);
        let mut network = wire_network(net_idx, size);
        if let Some(table) = raw_data.and_then(|data| data.field("styleOverrideTable"))
            && let KiwiValue::Object(fields) = &mut network
        {
            fields.insert("styleOverrideTable".to_owned(), table.clone());
        }
        ins(nc, "vectorData", network);
    }
    let default = vd
        .winding_rule
        .as_deref()
        .and_then(norm_winding)
        .unwrap_or("NONZERO");
    let fill_windings = Windings {
        rules: &vd.path_winding_rules,
        default,
    };

    if kept_net.is_none() && !vd.outline.is_empty() {
        let outline = parse_paths(&vd.outline)?;
        insert_network(nc, &outline, vd, fill_windings, out_sz, budget, blobs)?;
    }

    // Without a stored node there is nothing the outline in words could be out of date with.
    let stored_stroke_current = match raw_nc {
        Some(raw) => raw_nc_matches_stored_stroke_geometry(raw, node, out_sz.0, out_sz.1),
        None => node.kind == NodeKind::Vector || !vd.baked_stroke_paths.is_empty(),
    };
    let vector_outline_current =
        stored_stroke_current && (kept_net.is_some() || vd.network_blob_index.is_none());

    // Figma draws strokes only from strokeGeometry, so a vector authored without one, or whose
    // stroke/stroke_look was edited relative to raw_nc, needs a fresh outline expanded.
    let mut omit_fill = false;
    let has_stored_vector_stroke =
        !vd.stroke_geometry_blobs.is_empty() || !vd.baked_stroke_paths.is_empty();
    let needs_fresh_vector_stroke = node.kind == NodeKind::Vector
        && ((!has_stored_vector_stroke && vd.stroke_path_commands.is_empty())
            || !vector_outline_current);
    if needs_fresh_vector_stroke && let Some(stroke) = visible_stroke(node) {
        let net_blob = match kept_net {
            Some(idx) => BlobBytesLookup::Table(blobs).get_payload(idx, budget)?,
            None => None,
        };
        let outcome = resolve_vector_stroke_centerline(
            node,
            vd,
            Some(stroke),
            raw_nc,
            net_blob.as_ref().map(|(b, _)| b.as_ref()),
            out_sz,
            (1.0, 1.0),
            true,
            budget,
        )?;
        for (code, message) in outcome.diagnostics {
            diagnostics.push(CapabilityDiagnostic {
                code: code.to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message,
            });
        }
        let outlines = match outcome.plan {
            Some(VectorStrokePlan::VertexStyledArea(area)) => {
                let mut commands = Vec::new();
                push_path_segments(&mut commands, &area);
                vec![wire_geom("NONZERO", blobs.intern(commands)?)]
            }
            Some(VectorStrokePlan::Lines { cmds, paths }) => expand_vector_strokes(
                node,
                &cmds,
                &paths,
                stroke,
                outcome.closed,
                budget,
                blobs,
                diagnostics,
            )?,
            None => Vec::new(),
        };
        // An unfilled open path has no fill edge; Figma would paint fillGeometry as an area.
        omit_fill = !outlines.is_empty()
            && !outcome.closed
            && node.fills.is_empty()
            && vd.fill_geometry_blobs.is_empty();
        if !outlines.is_empty() {
            ins(nc, "strokeGeometry", KiwiValue::Array(outlines));
        }
    }

    // Figma stores a network for every vector, painted or not; the centre line of a stroke says more than its fill.
    if matches!(node.kind, NodeKind::Vector | NodeKind::Icon)
        && kept_net.is_none()
        && vd.outline.is_empty()
    {
        let words = [&vd.stroke_path_commands, &vd.path_commands];
        if let Some(words) = words.into_iter().find(|words| !words.is_empty()) {
            let paths = parse_paths(words)?;
            insert_network(nc, &paths, vd, fill_windings, out_sz, budget, blobs)?;
        }
    }

    if !omit_fill
        && let Some(fill) = geometry_entries(
            &vd.fill_geometry_blobs,
            &vd.path_commands,
            fill_windings,
            blobs,
        )?
    {
        ins(nc, "fillGeometry", fill);
    }

    let allow_stroke_geom = if node.kind == NodeKind::Vector {
        vector_outline_current
    } else {
        !node.strokes.is_empty() && stored_stroke_current
    };
    if !allow_stroke_geom {
        return Ok(());
    }
    let stroke_windings = Windings {
        rules: &vd.baked_stroke_windings,
        default,
    };
    if let Some(stroke) = geometry_entries(
        &vd.stroke_geometry_blobs,
        &vd.baked_stroke_paths,
        stroke_windings,
        blobs,
    )? {
        ins(nc, "strokeGeometry", stroke);
    } else if !vd.stroke_path_commands.is_empty() {
        let tbl = BlobBytesLookup::Table(blobs);
        if let Some((psg, _)) =
            match_preserved_stroke_geometry(raw_nc, tbl, &vd.stroke_path_commands, budget)?
        {
            let sg = psg
                .into_iter()
                .map(|(r, i)| wire_geom(norm_winding(&r).unwrap_or(default), i))
                .collect();
            ins(nc, "strokeGeometry", KiwiValue::Array(sg));
        } else if let Some(stroke) = visible_stroke(node) {
            let closed = all_closed(&parse_paths(&vd.path_commands)?);
            let paths = parse_paths(&vd.stroke_path_commands)?;
            let sg = expand_vector_strokes(
                node,
                &vd.stroke_path_commands,
                &paths,
                stroke,
                closed,
                budget,
                blobs,
                diagnostics,
            )?;
            if !sg.is_empty() {
                ins(nc, "strokeGeometry", KiwiValue::Array(sg));
            }
        }
    }
    Ok(())
}

/// Writes the outline of the icon that `node` shows, filled with the paints of the node; `false` for other nodes.
pub(super) fn export_icon_geometry(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    (width, height): (f32, f32),
    budget: &RequestMemoryBudget,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<bool> {
    if !(width > 0.0 && height > 0.0) {
        return Ok(false);
    }
    let Some(icon) = icon_outline::of_node(node, budget)? else {
        return Ok(false);
    };
    // The network stays in the units of the icon, so that all sizes of it share one blob.
    let network = blobs.intern(icon.network.clone())?;
    ins(nc, "vectorData", wire_network(network, icon.size));
    let to_layer = Transform::from_scale(width / icon.size.0, height / icon.size.1);
    let mut fills = Vec::with_capacity(icon.areas.len());
    for (area, rule) in &icon.areas {
        if let Some(area) = area.clone().transform(to_layer) {
            let mut commands = Vec::new();
            push_path_segments(&mut commands, &area);
            fills.push(wire_geom(rule, blobs.intern(commands)?));
        }
    }
    ins(nc, "fillGeometry", KiwiValue::Array(fills));
    Ok(true)
}

/// Whether the preserved network still says what the text says of the vertices.
fn states_the_same_vertices(
    node: &NodeRecord,
    vd: &VectorData,
    raw_nc: Option<&KiwiValue>,
    network: u32,
    budget: &RequestMemoryBudget,
    blobs: &BlobTable<'_>,
) -> DesignResult<bool> {
    let Some(raw) = raw_nc else {
        return Ok(false);
    };
    let Some((blob, _res)) = BlobBytesLookup::Table(blobs).get_payload(network, budget)? else {
        return Ok(false);
    };
    let mut retained = budget.try_reserve(0)?;
    let mut diagnostics = ImportDiagnostics::default();
    let found = vertex_styles::of_node(
        raw,
        &blob,
        None,
        vd.lacks_its_line(),
        &node.id,
        budget,
        &mut retained,
        &mut diagnostics,
    )?;
    Ok(found.outline == vd.outline && found.styles == vd.vertex_styles)
}

/// Writes the network of `paths` with the styles of its vertices.
fn insert_network(
    nc: &mut BTreeMap<String, KiwiValue>,
    paths: &[Option<Path>],
    vd: &VectorData,
    windings: Windings<'_>,
    size: (f32, f32),
    budget: &RequestMemoryBudget,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<()> {
    let contours: Vec<(&Path, &str)> = paths
        .iter()
        .enumerate()
        .filter_map(|(i, p)| Some((p.as_ref()?, windings.rule(i))))
        .collect();
    let (table, ids) = vertex_styles::to_wire(&vd.vertex_styles);
    let Some(blob) = encode_vector_network_blob(&contours, &ids, budget)? else {
        return Ok(());
    };
    let mut network = wire_network(blobs.intern(blob)?, size);
    if !ids.is_empty()
        && let KiwiValue::Object(fields) = &mut network
    {
        fields.insert("styleOverrideTable".to_owned(), table);
    }
    ins(nc, "vectorData", network);
    Ok(())
}

fn wire_geom(rule: &str, blob: u32) -> KiwiValue {
    kv([
        ("windingRule", KiwiValue::enum_named(rule)),
        ("commandsBlob", KiwiValue::Uint(blob)),
    ])
}

fn wire_network(blob: u32, (w, h): (f32, f32)) -> KiwiValue {
    kv([
        ("vectorNetworkBlob", KiwiValue::Uint(blob)),
        ("normalizedSize", vector_to_kiwi(w, h)),
    ])
}

fn norm_winding(raw: &str) -> Option<&'static str> {
    if raw.eq_ignore_ascii_case("odd") || raw.eq_ignore_ascii_case("evenodd") {
        Some("ODD")
    } else if raw.eq_ignore_ascii_case("nonzero") {
        Some("NONZERO")
    } else {
        None
    }
}

/// Geometry entries for preserved blob ids, else for freshly encoded `cmds`; `None` without either.
fn geometry_entries(
    ids: &[u32],
    cmds: &[String],
    windings: Windings<'_>,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<Option<KiwiValue>> {
    let mut entries = Vec::with_capacity(ids.len().max(cmds.len()));
    if !ids.is_empty() {
        for (i, &idx) in ids.iter().enumerate() {
            entries.push(wire_geom(windings.rule(i), idx));
        }
    } else {
        for (i, cmd) in cmds.iter().enumerate() {
            let blob = blobs.intern(encode_commands_blob(cmd)?)?;
            entries.push(wire_geom(windings.rule(i), blob));
        }
    }
    Ok((!entries.is_empty()).then_some(KiwiValue::Array(entries)))
}

fn visible_stroke(node: &NodeRecord) -> Option<&Stroke> {
    node.strokes.iter().find(|s| {
        s.paint.visible && s.paint.opacity > 0.0 && s.weight.is_finite() && s.weight > 0.0
    })
}

fn parse_paths(cmds: &[String]) -> DesignResult<Vec<Option<Path>>> {
    cmds.iter().map(|cmd| parse_svg_path_strict(cmd)).collect()
}

/// Whether every path draws and has only closed subpaths. `false` without paths.
fn all_closed(paths: &[Option<Path>]) -> bool {
    !paths.is_empty()
        && paths
            .iter()
            .all(|p| p.as_ref().is_some_and(all_subpaths_closed))
}

#[allow(clippy::too_many_arguments)]
fn expand_vector_strokes(
    node: &NodeRecord,
    centerlines: &[String],
    paths: &[Option<Path>],
    stroke: &Stroke,
    closed: bool,
    budget: &RequestMemoryBudget,
    blobs: &mut BlobTable<'_>,
    diagnostics: &mut DiagnosticList,
) -> DesignResult<Vec<KiwiValue>> {
    if let Some(look) = node
        .stroke_look
        .as_deref()
        .filter(|look| look.has_variable_width() || look.has_wavering())
    {
        let mut entries = Vec::with_capacity(paths.len());
        for (cmd, path_opt) in centerlines.iter().zip(paths.iter()) {
            let Some(path) = path_opt.as_ref() else {
                continue;
            };
            let outcome = stroke_look_outline(path, stroke, !closed, look, budget)?;
            for (code, message) in outcome.diagnostics {
                diagnostics.push(CapabilityDiagnostic {
                    code: code.to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message,
                });
            }
            match outcome.outline {
                StrokeLookResult::Drawn(Some(area)) => {
                    let mut commands = Vec::new();
                    push_path_segments(&mut commands, &area);
                    entries.push(wire_geom("NONZERO", blobs.intern(commands)?));
                }
                StrokeLookResult::Drawn(None) => {}
                StrokeLookResult::FallbackEven => {
                    let baked = straddling(stroke, closed);
                    if let Some(blob) =
                        expand_stroke_centerline_to_commands_blob(cmd, &baked, budget)?
                    {
                        entries.push(wire_geom("NONZERO", blobs.intern(blob)?));
                    }
                }
            }
        }
        return Ok(entries);
    }
    expand_strokes(centerlines, stroke, closed, budget, blobs)
}

fn expand_strokes(
    centerlines: &[String],
    stroke: &Stroke,
    closed: bool,
    budget: &RequestMemoryBudget,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<Vec<KiwiValue>> {
    let baked = straddling(stroke, closed);
    let mut entries = Vec::with_capacity(centerlines.len());
    for cmd in centerlines {
        if let Some(blob) = expand_stroke_centerline_to_commands_blob(cmd, &baked, budget)? {
            entries.push(wire_geom("NONZERO", blobs.intern(blob)?));
        }
    }
    Ok(entries)
}
