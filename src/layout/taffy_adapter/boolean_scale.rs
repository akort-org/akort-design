//! How the operands of a boolean scale with it: the one definition for layout, invalidation and diagnostics.

use super::resolve_occ::{resolve_occurrence, resolve_occurrence_node};
use super::style_map::is_auto_layout;
use super::transforms::{is_resized, sanitize_coord, sanitize_non_neg};
use crate::ir::binding::{BindingField, binding_covers_field, effective_binding};
use crate::ir::{
    AkDesignDocument, Constraints, NodeId, NodeKind, NodeRecord, OccurrenceId, ResolvedView,
    SizingMode, VariableValue, normalize_f32,
};
use crate::layout::bounds::{build_local_transform2d, transform_point_2d, transformed_rect_aabb};
use crate::variables::resolve::resolve_occurrence_token_ref;

/// Entries of a rotation below this are zero, and factors this close (relatively) are equal.
const TURN_EPSILON: f32 = 1e-4;

/// The box of an operand in a boolean that is scaled, before its own rotation and flips.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ScaledOperand {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    /// The factors along the axes of the operand itself, for what lies inside it.
    pub(crate) scale: [f32; 2],
    /// Whether the true result is skewed, which a box with an angle cannot state, so this one is an approximation.
    pub(crate) is_skewed: bool,
}

/// Scales an operand by `[sx, sy]` along the axes of its boolean.
pub(crate) fn scale_operand(node: &NodeRecord, [sx, sy]: [f32; 2]) -> ScaledOperand {
    let (x, y) = (
        sanitize_coord(node.transform.m02),
        sanitize_coord(node.transform.m12),
    );
    let (w, h) = (sanitize_non_neg(node.width), sanitize_non_neg(node.height));
    let plain = |is_skewed| ScaledOperand {
        x: normalize_f32(x * sx),
        y: normalize_f32(y * sy),
        width: normalize_f32(w * sx),
        height: normalize_f32(h * sy),
        scale: [sx, sy],
        is_skewed,
    };
    let turn = build_local_transform2d(0.0, 0.0, w, h, node);
    let is_zero = |a: f32, b: f32| a.abs() <= TURN_EPSILON && b.abs() <= TURN_EPSILON;
    if (sx - sy).abs() <= TURN_EPSILON * sx.max(sy) || is_zero(turn.m01, turn.m10) {
        return plain(false);
    }
    if !is_zero(turn.m00, turn.m11) {
        return plain(true);
    }
    // After a quarter turn the width runs along the height of the boolean; the middle is what scales in place.
    let (width, height) = (normalize_f32(w * sy), normalize_f32(h * sx));
    let middle = transform_point_2d(turn, w * 0.5, h * 0.5);
    let turned = build_local_transform2d(0.0, 0.0, width, height, node);
    let new_middle = transform_point_2d(turned, width * 0.5, height * 0.5);
    ScaledOperand {
        x: normalize_f32((x + middle.0) * sx - new_middle.0),
        y: normalize_f32((y + middle.1) * sy - new_middle.1),
        width,
        height,
        scale: [sy, sx],
        is_skewed: false,
    }
}

/// The factors by which a boolean, or a group inside one, scales its operands when it is `laid_out` at a size.
///
/// `inherited` is what the boolean around it asks for; it stands in where the node states no size of its own.
/// The outermost boolean without a size, as with `w=fill`, starts from the extent of its operands.
pub(crate) fn operands_scale(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    laid_out: [f32; 2],
    inherited: Option<[f32; 2]>,
) -> [f32; 2] {
    let reference = reference_size(doc, resolved, occ_id, node);
    let ratio = |from: f32, to: f32| if is_resized(from, to) { to / from } else { 1.0 };
    let mut extent = None;
    [0, 1].map(|axis| {
        if reference[axis] > 0.0 {
            return ratio(reference[axis], laid_out[axis]);
        }
        if let Some(inherited) = inherited {
            return inherited[axis];
        }
        if laid_out[axis] <= 0.0 {
            return 1.0;
        }
        let extent =
            extent.get_or_insert_with(|| extent_of_children(doc, resolved, occ_id, &node.id));
        ratio(extent[axis], laid_out[axis])
    })
}

/// The size at which the operands were placed, which an instance override does not change; 0 where none is stated.
fn reference_size(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
) -> [f32; 2] {
    let own = [node.width, node.height].map(sanitize_non_neg);
    let Some(shown) = resolved.instances.get(occ_id) else {
        return own;
    };
    let Some(authored_node) = doc.nodes.get(&shown.source_node_id) else {
        return own;
    };
    let authored = [authored_node.width, authored_node.height].map(sanitize_non_neg);
    let effective = [shown.effective_node.width, shown.effective_node.height];
    let active_modes = if !resolved.active_modes.is_empty() {
        &resolved.active_modes
    } else {
        &resolved.tokens.active_modes
    };
    let authored_bound = |field: BindingField| -> Option<f32> {
        let token_ref = effective_binding(&authored_node.variable_bindings.fields, field)?;
        match resolve_occurrence_token_ref(
            doc,
            occ_id,
            &resolved.instances,
            active_modes,
            token_ref,
        ) {
            Ok(VariableValue::Float(value)) => {
                let bound = sanitize_non_neg(value);
                (bound > 0.0).then_some(bound)
            }
            _ => None,
        }
    };
    let fields = [BindingField::Width, BindingField::Height];
    [0, 1].map(|axis| {
        if authored[axis] > 0.0 {
            authored[axis]
        } else if effective[axis] > 0.0 {
            authored_bound(fields[axis]).unwrap_or(0.0)
        } else if effective_binding(&shown.effective_node.variable_bindings.fields, fields[axis])
            != effective_binding(&authored_node.variable_bindings.fields, fields[axis])
        {
            authored_bound(fields[axis]).unwrap_or(own[axis])
        } else {
            // Nothing but a variable states this side, so the operands were placed at its value.
            own[axis]
        }
    })
}

/// How far the visible children of a node reach to the right and down from its origin, as they are stated.
fn extent_of_children(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
) -> [f32; 2] {
    let children = resolve_occurrence(doc, resolved, occ_id, source_id)
        .map_or_else(Vec::new, |own| own.children);
    let mut extent = [0.0_f32; 2];
    for (child_occ, child_src) in &children {
        let Some(child) = resolve_occurrence_node(doc, resolved, child_occ, child_src) else {
            continue;
        };
        if !child.visible {
            continue;
        }
        let mut size = [child.width, child.height].map(sanitize_non_neg);
        let is_container = matches!(child.kind, NodeKind::BooleanOperation | NodeKind::Group);
        if is_container && size.contains(&0.0) {
            let inner = extent_of_children(doc, resolved, child_occ, child_src);
            size = [0, 1].map(|axis| {
                if size[axis] > 0.0 {
                    size[axis]
                } else {
                    inner[axis]
                }
            });
        }
        let [w, h] = size;
        let at = build_local_transform2d(child.transform.m02, child.transform.m12, w, h, &child);
        let (_, _, right, bottom) = transformed_rect_aabb(at, 0.0, 0.0, w, h);
        extent = [extent[0].max(right), extent[1].max(bottom)];
    }
    extent
}

/// Whether `key` binds a width, height, size shorthand, or min/max size limit.
fn is_size_or_limit_binding(key: &str) -> bool {
    [
        BindingField::Width,
        BindingField::Height,
        BindingField::MinWidth,
        BindingField::MaxWidth,
        BindingField::MinHeight,
        BindingField::MaxHeight,
    ]
    .into_iter()
    .any(|field| binding_covers_field(key, field))
}

/// Whether layout can give a boolean, or a group inside one, another size than it states; instance overrides aside.
pub(crate) fn layout_may_resize(node: &NodeRecord, parent: Option<&NodeRecord>) -> bool {
    let limits = [
        node.min_width,
        node.max_width,
        node.min_height,
        node.max_height,
    ];
    node.layout_sizing_h == SizingMode::Fill
        || node.layout_sizing_v == SizingMode::Fill
        || node.layout_grow > 0.0
        || node.constraints != Constraints::default()
        || limits.iter().any(Option::is_some)
        || node
            .variable_bindings
            .fields
            .keys()
            .any(|key| is_size_or_limit_binding(key))
        || parent.is_some_and(is_auto_layout)
}

#[cfg(test)]
#[path = "boolean_scale_tests.rs"]
mod tests;
