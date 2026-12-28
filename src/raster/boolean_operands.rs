//! What a layer adds to the Boolean operation above it, and the Boolean as one shape.
use kurbo::Affine;
use tiny_skia::FillRule;

use super::boolean_outline::{BooleanShape, outline_of, skia_path};
use super::display_list::record_fills::is_visible_paint;
use super::display_list::record_strokes::{
    expand_stroke_path_for_scale, per_side_stroke, stroke_spec,
};
use super::display_list::{PathData, StrokeAlignClip};
use super::paint::{StrokeLookResult, node_has_active_wavering, stroke_look_outline};
use super::vector_outline::{StrokeGeometry, path_text, resolve_node_stroke_geometry};
use super::{
    build_node_local_transform, build_node_path, resolve_fill_rule, resolve_occurrence_box,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BooleanOp, NodeKind, NodeRecord, ResolvedView, Stroke, VectorData,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence};
use crate::limits::{MAX_AST_DEPTH, RequestMemoryBudget};
use crate::raster::transforms::{skia_to_transform2d, transform2d_to_affine};

/// What a child layer contributes to an enclosing Boolean operation.
pub(crate) enum OperandShape<'a> {
    Borrowed(&'a NodeRecord),
    Owned(Box<NodeRecord>),
    /// Explicitly empty geometry (e.g. a stroke-only operand whose stroke has zero area).
    Empty,
}

impl OperandShape<'_> {
    pub(crate) fn as_node(&self) -> Option<&NodeRecord> {
        match self {
            Self::Borrowed(node) => Some(node),
            Self::Owned(node) => Some(node),
            Self::Empty => None,
        }
    }
}

/// Result of resolving a Boolean operand, including any stroke-look diagnostics.
pub(crate) struct OperandOutcome<'a> {
    pub(crate) shape: OperandShape<'a>,
    pub(crate) problem: Option<&'static str>,
    pub(crate) diagnostics: Vec<(&'static str, String)>,
}

/// The layer whose filled path is what `node` adds, why that is only an approximation, and any diagnostics.
///
/// Figma takes the stroke of a layer without a fill, and ignores the stroke of a filled one.
pub(crate) fn operand<'a>(
    node: &'a NodeRecord,
    [w, h]: [f32; 2],
    budget: &RequestMemoryBudget,
) -> DesignResult<OperandOutcome<'a>> {
    let strokes = || node.strokes.iter().filter(|s| is_visible_paint(&s.paint));
    let takes_fill = matches!(node.kind, NodeKind::BooleanOperation | NodeKind::Image)
        || node.fills.iter().any(is_visible_paint);
    if takes_fill || strokes().next().is_none() {
        return Ok(OperandOutcome {
            shape: OperandShape::Borrowed(node),
            problem: None,
            diagnostics: Vec::new(),
        });
    }
    let mut parts = Vec::new();
    let mut diagnostics = Vec::new();
    for stroke in strokes() {
        parts.extend(stroke_shape(
            node,
            stroke,
            [w, h],
            budget,
            &mut diagnostics,
        )?);
    }
    if parts.is_empty() {
        return Ok(OperandOutcome {
            shape: OperandShape::Empty,
            problem: None,
            diagnostics,
        });
    }
    let area = BooleanShape::Combine {
        op: BooleanOp::Union,
        parts,
    };
    Ok(match outline_of(&area) {
        Ok(Some(outline)) => match skia_path(&outline, Affine::IDENTITY) {
            Some(path) => OperandOutcome {
                shape: OperandShape::Owned(Box::new(as_vector(node, Some(&path), [w, h]))),
                problem: None,
                diagnostics,
            },
            None => OperandOutcome {
                shape: OperandShape::Empty,
                problem: None,
                diagnostics,
            },
        },
        Ok(None) => OperandOutcome {
            shape: OperandShape::Empty,
            problem: None,
            diagnostics,
        },
        Err(reason) => OperandOutcome {
            shape: OperandShape::Borrowed(node),
            problem: Some(reason),
            diagnostics,
        },
    })
}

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

fn stroke_shape(
    node: &NodeRecord,
    stroke: &Stroke,
    [w, h]: [f32; 2],
    budget: &RequestMemoryBudget,
    diagnostics: &mut Vec<(&'static str, String)>,
) -> DesignResult<Option<BooleanShape>> {
    let leaf = |path: &tiny_skia::Path, rule: FillRule| {
        BooleanShape::leaf(path, Affine::IDENTITY, rule == FillRule::EvenOdd)
    };
    if let Some(sides) = per_side_stroke(node, stroke, [w, h], budget)? {
        if node
            .stroke_look
            .as_deref()
            .is_some_and(crate::ir::StrokeLook::has_variable_width)
        {
            diagnostics.push((
                "StrokeLookNotDrawn",
                "the changing width of this stroke is ignored with per-side weights; it is an even line"
                    .to_owned(),
            ));
        }
        if node_has_active_wavering(node) {
            diagnostics.push((
                "StrokeLookNotDrawn",
                "the wavering of this stroke is ignored with per-side weights; it is an even line"
                    .to_owned(),
            ));
        }
        return Ok(sides.map(|sides| leaf(&sides.path, sides.fill_rule.to_skia())));
    }
    let Some(geom) = resolve_node_stroke_geometry(node, w, h, stroke)? else {
        return Ok(None);
    };
    let (path, is_open, weight, thin) = match geom {
        StrokeGeometry::BakedOutlines {
            outlines,
            fill_path,
        } => {
            let parts: Vec<BooleanShape> =
                outlines.iter().map(|(p, rule)| leaf(p, *rule)).collect();
            if parts.is_empty() {
                return Ok(None);
            }
            let band = BooleanShape::Combine {
                op: BooleanOp::Union,
                parts,
            };
            if let Some(fill) = fill_path {
                let op = match stroke.align {
                    crate::ir::StrokeAlign::Inside => BooleanOp::Intersect,
                    crate::ir::StrokeAlign::Outside => BooleanOp::Subtract,
                    crate::ir::StrokeAlign::Center => return Ok(Some(band)),
                };
                let inside = leaf(&fill, resolve_fill_rule(node));
                return Ok(Some(BooleanShape::Combine {
                    op,
                    parts: vec![band, inside],
                }));
            }
            return Ok(Some(band));
        }
        StrokeGeometry::Centerline {
            path,
            open_shape,
            weight,
            thin,
        } => (path, open_shape, weight, thin),
    };
    if let Some(look) = node
        .stroke_look
        .as_deref()
        .filter(|look| look.has_variable_width() || look.has_wavering())
    {
        let mut eff_stroke = stroke.clone();
        if thin.is_some() {
            eff_stroke.weight = weight;
            eff_stroke.align = crate::ir::StrokeAlign::Center;
        }
        let outcome = stroke_look_outline(&path, &eff_stroke, is_open, look, budget)?;
        diagnostics.extend(outcome.diagnostics);
        match outcome.outline {
            StrokeLookResult::Drawn(Some(outline)) => {
                let band = leaf(&outline, FillRule::Winding);
                let op = match eff_stroke.align {
                    crate::ir::StrokeAlign::Inside if !is_open => BooleanOp::Intersect,
                    crate::ir::StrokeAlign::Outside if !is_open => BooleanOp::Subtract,
                    _ => return Ok(Some(band)),
                };
                let inside = leaf(&path, resolve_fill_rule(node));
                return Ok(Some(BooleanShape::Combine {
                    op,
                    parts: vec![band, inside],
                }));
            }
            StrokeLookResult::Drawn(None) => return Ok(None),
            StrokeLookResult::FallbackEven => {}
        }
    }
    let mut spec = stroke_spec(node, stroke, [w, h], is_open);
    if thin.is_some() {
        spec.weight = weight;
    }
    let data = PathData::from_tiny_skia_path(&path);
    let area = expand_stroke_path_for_scale(&data, [w, h], &spec, 1.0, budget)?;
    let Some(area) = area else {
        return Ok(None);
    };
    let mut parts = Vec::new();
    if let Some(band) = area.stroke_path.to_tiny_skia_path() {
        parts.push(leaf(&band, area.fill_rule.to_skia()));
    }
    if let Some(caps) = area
        .arrow_caps_path
        .and_then(|caps| caps.to_tiny_skia_path())
    {
        parts.push(leaf(&caps, FillRule::Winding));
    }
    let band = BooleanShape::Combine {
        op: BooleanOp::Union,
        parts,
    };
    let op = match area.align_clip {
        StrokeAlignClip::None => return Ok(Some(band)),
        StrokeAlignClip::Inside => BooleanOp::Intersect,
        StrokeAlignClip::Outside => BooleanOp::Subtract,
    };
    let inside = leaf(&path, resolve_fill_rule(node));
    Ok(Some(BooleanShape::Combine {
        op,
        parts: vec![band, inside],
    }))
}

/// The Boolean `occ` in its own space; `None` without any part.
pub(crate) fn boolean_shape(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    abs_origin: (f32, f32),
    to_space: Affine,
    budget: &RequestMemoryBudget,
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
            let nested = boolean_shape(doc, resolved, &child, (x, y), to_space, budget, depth + 1)?;
            parts.extend(nested);
            continue;
        }
        let outcome = operand(node, [w, h], budget)?;
        match outcome.shape.as_node() {
            None => parts.push(BooleanShape::empty()),
            Some(node) => {
                if let Some(path) = build_node_path(node, w, h)? {
                    let even_odd = resolve_fill_rule(node) == FillRule::EvenOdd;
                    parts.push(BooleanShape::leaf(&path, to_space, even_odd));
                }
            }
        }
    }
    let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);
    Ok((!parts.is_empty()).then_some(BooleanShape::Combine { op, parts }))
}

#[cfg(test)]
#[path = "boolean_operands_tests.rs"]
mod tests;
