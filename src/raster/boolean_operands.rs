//! A Boolean operation as one shape.
use kurbo::Affine;
use tiny_skia::FillRule;

use super::boolean_outline::BooleanShape;
use super::vector_outline::path_text;
use super::{
    build_node_local_transform, build_node_path, resolve_fill_rule, resolve_occurrence_box,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{AkDesignDocument, BooleanOp, NodeKind, NodeRecord, ResolvedView, VectorData};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::limits::MAX_AST_DEPTH;
use crate::raster::transforms::{skia_to_transform2d, transform2d_to_affine};

/// `node` with `path` as its outline and nothing else changed.
pub(crate) fn as_vector(
    node: &NodeRecord,
    path: Option<&tiny_skia::Path>,
    [w, h]: [f32; 2],
) -> NodeRecord {
    NodeRecord {
        kind: NodeKind::Vector,
        vector: Some(VectorData {
            path_commands: path.map(path_text).into_iter().collect(),
            winding_rule: Some("NONZERO".to_owned()),
            ..VectorData::default()
        }),
        width: w,
        height: h,
        ..node.clone()
    }
}

/// The Boolean `occ` in its own space; `None` without any part.
pub(crate) fn boolean_shape(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    abs_origin: (f32, f32),
    to_space: Affine,
    depth: usize,
) -> DesignResult<Option<BooleanShape>> {
    if depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    let mut parts = Vec::new();
    for (child_occ, child_src) in &occ.children {
        let child = resolve_occurrence(doc, resolved, child_occ, child_src);
        let Some(child) = child.filter(|child| child.node.visible && child.node.opacity > 0.0)
        else {
            continue;
        };
        let node = child.node.as_ref();
        let (x, y, w, h) = resolve_occurrence_box(resolved, &child.occ_id, node, Some(abs_origin));
        let local = build_node_local_transform(x - abs_origin.0, y - abs_origin.1, w, h, node);
        let to_space = to_space * transform2d_to_affine(skia_to_transform2d(local));
        if node.kind == NodeKind::BooleanOperation {
            let nested = boolean_shape(doc, resolved, &child, (x, y), to_space, depth + 1)?;
            parts.extend(nested);
            continue;
        }
        if let Some(path) = build_node_path(node, w, h)? {
            let even_odd = resolve_fill_rule(node) == FillRule::EvenOdd;
            parts.push(BooleanShape::leaf(&path, to_space, even_odd));
        }
    }
    let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);
    Ok((!parts.is_empty()).then_some(BooleanShape::Combine { op, parts }))
}
