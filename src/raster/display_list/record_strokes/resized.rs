//! The stroke of a vector that an instance or its parent draws at another size.

use tiny_skia::{Path, Transform};

use super::*;
use crate::ir::VectorData;
use crate::kiwi::convert::vertices_at_size;
use crate::raster::vector_outline::resized_outline;

/// The stroke of a vector at another size than its own.
pub(super) enum ResizedStroke {
    Line(Path),
    /// Already with the caps and joins of single vertices.
    Area(Path),
}

/// Applies what single vertices and the radius change to the stroke along `line`.
pub(super) fn resized_vector_stroke(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source_id: &NodeId,
    net_idx: u32,
    size: (f32, f32),
    scale: Transform,
) -> DesignResult<Option<ResizedStroke>> {
    let line = decode_resized_vector_stroke_path(ctx, node, source_id, net_idx, size, scale)?;
    let Some(line) = line else {
        return Ok(None);
    };
    let Some(vertices) = resized_vertices(ctx, node, source_id, net_idx, size)? else {
        return Ok(Some(ResizedStroke::Line(line)));
    };
    let budget = ctx.budget.clone();
    let mixed = node
        .strokes
        .iter()
        .find(|s| s.weight > 0.0 && mixes_caps_or_joins(&vertices, s));
    let stroke = match mixed {
        Some(stroke) => {
            if node
                .stroke_look
                .as_deref()
                .is_some_and(StrokeLook::has_variable_width)
            {
                ctx.emit_diag(
                    "StrokeLookNotDrawn",
                    node.id.as_str(),
                    "the changing width of this stroke is ignored with per-vertex caps or joins; it is an even line"
                        .to_owned(),
                )?;
            }
            if node_has_active_wavering(node) {
                ctx.emit_diag(
                    "StrokeLookNotDrawn",
                    node.id.as_str(),
                    "the wavering of this stroke is ignored with per-vertex caps or joins; it is an even line"
                        .to_owned(),
                )?;
            }
            let stroke = straddling(stroke, all_subpaths_closed(&line));
            let area = stroke_with_vertex_styles(node, &vertices, &stroke, None, &budget);
            area.map(|area| area.map(ResizedStroke::Area))
        }
        None => {
            let own = NodeRecord {
                vector: Some(vertices),
                ..node.clone()
            };
            let round = resized_outline(&own, Transform::identity());
            round.map(|round| round.map(ResizedStroke::Line))
        }
    };
    match stroke {
        Ok(stroke) => Ok(Some(stroke.unwrap_or(ResizedStroke::Line(line)))),
        Err(error @ DesignError::LimitExceeded { .. }) => Err(error),
        Err(error) => {
            let msg =
                format!("the stroke of this resized vector ignores its single vertices: {error}");
            ctx.emit_diag("VectorRadiusIgnored", node.id.as_str(), msg)?;
            Ok(Some(ResizedStroke::Line(line)))
        }
    }
}

/// The vertices of the stored network at `size` that differ from their node; `None` without any.
fn resized_vertices(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source_id: &NodeId,
    net_idx: u32,
    (w, h): (f32, f32),
) -> DesignResult<Option<VectorData>> {
    let Ok(preserved) = preserved_with_blob(ctx.doc, net_idx) else {
        return Ok(None);
    };
    let _ = ctx.ensure_wire_reader()?;
    let guid = resolve_wire_guid(preserved, node, Some(source_id));
    let (Some(guid), Some((reader, schema))) = (guid, ctx.wire_reader()) else {
        return Ok(None);
    };
    let store = &preserved.wire_store;
    let change =
        reader.decode_primary_node_change(schema, store, guid, &ctx.budget, &ctx.limits)?;
    let blob = resolve_preserved_blob_payload(Some(reader), preserved, net_idx, &ctx.budget)?;
    let (Some((change, _res)), Some((blob, _blob_res))) = (change, blob) else {
        return Ok(None);
    };
    let found = vertices_at_size(&change, blob.as_ref(), [w, h], &node.id, &ctx.budget)?;
    Ok(Some(found).filter(|found| !found.outline.is_empty()))
}

fn decode_resized_vector_stroke_path(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source_id: &NodeId,
    net_idx: u32,
    (w, h): (f32, f32),
    scale_ts: Transform,
) -> DesignResult<Option<Path>> {
    let id = node.id.as_str();
    let preserved = match preserved_with_blob(ctx.doc, net_idx) {
        Ok(p) => p,
        Err(reason) => {
            let msg = format!("{reason}; falling back to baked stroke paths");
            ctx.emit_diag("ResizedVectorStrokeFallback", id, msg)?;
            return Ok(None);
        }
    };
    let _ = ctx.ensure_wire_reader()?;
    let guid = resolve_wire_guid(preserved, node, Some(source_id));
    let (mut sx, mut sy) = (scale_ts.sx, scale_ts.sy);
    if let (Some(g), Some((r, s))) = (guid, ctx.wire_reader())
        && let Some((nc, _)) =
            r.decode_primary_node_change(s, &preserved.wire_store, g, &ctx.budget, &ctx.limits)?
        && let Some(norm) = nc
            .field("vectorData")
            .and_then(|v| v.field("normalizedSize"))
    {
        let axis = |k, dim, cur| match norm.field(k).and_then(KiwiValue::as_f32) {
            Some(n) if n.is_finite() && n > 0.0 && dim > 0.0 => dim / n,
            _ => cur,
        };
        (sx, sy) = (axis("x", w, sx), axis("y", h, sy));
    }
    let net = decode_preserved_network(ctx, preserved, net_idx, (sx, sy))?;
    let cmds = net.map(network_centerline).unwrap_or_default();
    let (path, truncated) = build_vector_path_checked(&cmds);
    if truncated {
        let msg = "vector path command failed to parse and was truncated".to_owned();
        ctx.emit_diag("InvalidVectorPathTruncated", id, msg)?;
    }
    if path.is_none() {
        let msg = format!(
            "vector network blob {net_idx} yielded no stroke path; falling back to baked stroke paths"
        );
        ctx.emit_diag("ResizedVectorStrokeFallback", id, msg)?;
    }
    Ok(path)
}
