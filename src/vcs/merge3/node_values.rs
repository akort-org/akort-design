//! Values of a node that a merge cannot take field by field as they are: ids inside paints, and digits that follow from other fields.

use std::collections::BTreeMap;

use crate::ir::{
    NodeId, NodeRecord, PATTERN_SOURCE, Paint, PaintKind, PropertyValue, Stroke, Transform2D,
};
use crate::layout::is_stated_matrix;

/// Gives the source of each pattern among `paints` the id that `name` has for it.
fn rename_sources<'p>(
    paints: impl Iterator<Item = &'p mut Paint>,
    name: impl Fn(&NodeId) -> Option<NodeId>,
) {
    for paint in paints {
        if let PaintKind::Pattern { raw } = &mut paint.kind
            && let Some(PropertyValue::Object(fields)) = &mut raw.metadata
            && let Some(PropertyValue::String(source)) = fields.get_mut(PATTERN_SOURCE)
            && let Some(id) = name(&NodeId::new(source.as_str()))
        {
            *source = id.0;
        }
    }
}

pub(super) fn renamed_paints(
    paints: &[Paint],
    name: impl Fn(&NodeId) -> Option<NodeId>,
) -> Vec<Paint> {
    let mut own = paints.to_vec();
    rename_sources(own.iter_mut(), name);
    own
}

pub(super) fn renamed_strokes(
    strokes: &[Stroke],
    name: impl Fn(&NodeId) -> Option<NodeId>,
) -> Vec<Stroke> {
    let mut own = strokes.to_vec();
    rename_sources(own.iter_mut().map(|stroke| &mut stroke.paint), name);
    own
}

pub(super) fn has_pattern(node: &NodeRecord) -> bool {
    let strokes = node.strokes.iter().map(|stroke| &stroke.paint);
    let mut paints = node.fills.iter().chain(strokes);
    paints.any(|paint| matches!(paint.kind, PaintKind::Pattern { .. }))
}

pub(super) fn in_map(map: &BTreeMap<NodeId, NodeId>) -> impl Fn(&NodeId) -> Option<NodeId> + '_ {
    |id| map.get(id).cloned()
}

/// The stated digits of the merged placement: those of a side that turns like it. They follow from the other fields, so
/// they are never a conflict; where both sides changed the place, no side has all of them, and the turn alone counts.
pub(super) fn merged_matrix(merged: &NodeRecord, sides: [&NodeRecord; 3]) -> Option<Transform2D> {
    let is_same_place = |side: &NodeRecord| {
        (side.transform, side.width, side.height) == (merged.transform, merged.width, merged.height)
    };
    let turns_alike = |side: &NodeRecord| {
        (side.rotation, side.flip_x, side.flip_y) == (merged.rotation, merged.flip_x, merged.flip_y)
            && side
                .matrix
                .is_none_or(|matrix| is_stated_matrix(merged, matrix))
    };
    let same = sides
        .iter()
        .find(|side| is_same_place(side) && turns_alike(side));
    same.or_else(|| sides.iter().find(|side| turns_alike(side)))?
        .matrix
}
