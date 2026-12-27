//! The stroke of a vector that an instance or its parent draws at another size.

use tiny_skia::{Path, Transform};

use super::*;
use crate::kiwi::convert::{
    VectorStrokePlan, join_centerline_paths, resolve_vector_stroke_centerline,
};

/// The stroke of a vector at another size than its own.
pub(super) enum ResizedStroke {
    Line(Path),
    /// Already with the caps and joins of single vertices.
    Area(Path),
}

/// Applies what single vertices and the radius change to the stroke along the preserved network.
pub(super) fn resized_vector_stroke(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source_id: &NodeId,
    net_idx: u32,
    size: (f32, f32),
    scale: Transform,
) -> DesignResult<Option<ResizedStroke>> {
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
    let raw_nc = if let (Some(g), Some((r, s))) = (guid, ctx.wire_reader()) {
        r.decode_primary_node_change(s, &preserved.wire_store, g, &ctx.budget, &ctx.limits)?
    } else {
        None
    };
    let reader = ctx.wire_reader().map(|(r, _)| r);
    let Some((blob, _blob_res)) =
        resolve_preserved_blob_payload(reader, preserved, net_idx, &ctx.budget)?
    else {
        let msg = format!(
            "vector network blob {net_idx} yielded no stroke path; falling back to baked stroke paths"
        );
        ctx.emit_diag("ResizedVectorStrokeFallback", id, msg)?;
        return Ok(None);
    };
    let Some(vd) = node.vector.as_ref() else {
        return Ok(None);
    };
    let stroke = node.strokes.iter().find(|s| {
        s.paint.visible && s.paint.opacity > 0.0 && s.weight.is_finite() && s.weight > 0.0
    });
    let outcome = resolve_vector_stroke_centerline(
        node,
        vd,
        stroke,
        raw_nc.as_ref().map(|(nc, _)| nc),
        Some(blob.as_ref()),
        size,
        (scale.sx, scale.sy),
        false,
        &ctx.budget,
    )?;
    for (code, msg) in outcome.diagnostics {
        ctx.emit_diag(code, id, msg)?;
    }
    if outcome.truncated {
        let msg = "vector path command failed to parse and was truncated".to_owned();
        ctx.emit_diag("InvalidVectorPathTruncated", id, msg)?;
    }
    match outcome.plan {
        Some(VectorStrokePlan::VertexStyledArea(area)) => Ok(Some(ResizedStroke::Area(area))),
        Some(VectorStrokePlan::Lines { paths, .. }) => match join_centerline_paths(&paths) {
            Some(line) => Ok(Some(ResizedStroke::Line(line))),
            None => {
                let msg = format!(
                    "vector network blob {net_idx} yielded no stroke path; falling back to baked stroke paths"
                );
                ctx.emit_diag("ResizedVectorStrokeFallback", id, msg)?;
                Ok(None)
            }
        },
        None => {
            let msg = format!(
                "vector network blob {net_idx} yielded no stroke path; falling back to baked stroke paths"
            );
            ctx.emit_diag("ResizedVectorStrokeFallback", id, msg)?;
            Ok(None)
        }
    }
}
