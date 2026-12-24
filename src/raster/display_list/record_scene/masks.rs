//! What a mask cuts with, where that is not simply its picture.

use crate::ir::{
    BlendMode, ColorRgba, MaskKind, NodeKind, NodeRecord, Paint, PaintKind, StrokeAlign,
};
use crate::raster::exact::store;

use super::super::record_fills::{is_plain, is_visible_paint};
use super::closed_form::visible_strokes;
use super::shadows::{has_round_outline, has_visible_effect, has_visible_fill};

/// The kind a mask acts as.
///
/// Figma leaves out a square rect of one opaque colour, whatever its luminance, that covers all it masks. A smaller one
/// counts by its luminance, and so do a gradient, an ellipse and a translucent rect.
pub(crate) fn effective_mask_kind(
    node: &NodeRecord,
    covers_content: impl FnOnce() -> bool,
) -> MaskKind {
    let kind = node.mask_kind.unwrap_or(MaskKind::Alpha);
    if kind == MaskKind::Luminance && is_opaque_rect(node) && covers_content() {
        MaskKind::Alpha
    } else {
        kind
    }
}

fn is_opaque_rect(node: &NodeRecord) -> bool {
    let mut fills = node.fills.iter().filter(|fill| is_visible_paint(fill));
    let (Some(fill), None) = (fills.next(), fills.next()) else {
        return false;
    };
    let is_opaque = match &fill.kind {
        PaintKind::Solid { color, .. } => store(color.a * fill.opacity * node.opacity) == 255,
        _ => false,
    };
    let is_square = matches!(node.kind, NodeKind::Rectangle | NodeKind::RoundedRectangle)
        && !has_round_outline(node);
    is_square
        && is_opaque
        && is_plain(fill.blend_mode)
        && visible_strokes(node).next().is_none()
        && !has_visible_effect(node, |_| true)
}

/// Whether nothing at all is painted by a vector mask, which then hides all it masks; `has_children` if there may be more to it.
pub(crate) fn is_blank_mask(node: &NodeRecord, has_children: bool) -> bool {
    let may_be_seen_elsewhere = has_children
        || !node.kind.has_single_outline()
        || (node.kind == NodeKind::Image && node.image_asset.is_some());
    !may_be_seen_elsewhere && !has_visible_fill(node) && visible_strokes(node).next().is_none()
}

/// The node to draw in place of a vector mask whose strokes reach where its outline does not: they cut too, and
/// without a fill they cut alone. A frame without both cuts with its outline if it has children.
pub(crate) fn stroked_mask(node: &NodeRecord) -> Option<NodeRecord> {
    let has_fill = has_visible_fill(node);
    let mut strokes = visible_strokes(node).peekable();
    strokes.peek()?;
    if has_fill && strokes.all(|stroke| stroke.align == StrokeAlign::Inside) {
        return None;
    }
    let opaque = Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            token_ref: None,
        },
    };
    let mut strokes: Vec<_> = visible_strokes(node).cloned().collect();
    for stroke in &mut strokes {
        stroke.paint = opaque.clone();
    }
    Some(NodeRecord {
        fills: if has_fill { vec![opaque] } else { Vec::new() },
        strokes,
        effects: Vec::new(),
        ..node.clone()
    })
}
