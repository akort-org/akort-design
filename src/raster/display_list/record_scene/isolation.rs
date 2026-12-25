//! Which nodes Figma draws into a layer of their own, and which of these layers would not change a byte.

use crate::ir::{BlendMode, NodeKind, NodeRecord, StrokeAlign};
use crate::layout::ResolvedOccurrence;
use crate::raster::paint::CapShape;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::{has_opaque_fill, is_plain, is_visible_paint};
use super::super::{DisplayListBuilder, PaintCmd, PathVerb};
use super::child_boxes::shows_children;
use super::closed_form::visible_strokes;
use super::shadows::{has_round_outline, has_visible_effect, is_frame};

/// The operands of a Boolean are no children that show anything themselves.
fn has_children(occ: &ResolvedOccurrence<'_>) -> bool {
    !occ.children.is_empty() && occ.node.kind != NodeKind::BooleanOperation
}

fn has_blending_fill(node: &NodeRecord) -> bool {
    let mut fills = node.fills.iter();
    fills.any(|fill| is_visible_paint(fill) && !is_plain(fill.blend_mode))
}

/// Whether the fills cover the whole outline of the node with an opaque colour.
fn covers_its_outline(node: &NodeRecord) -> bool {
    let has_one_outline = !matches!(
        node.kind,
        NodeKind::Text | NodeKind::TextPath | NodeKind::Icon | NodeKind::BooleanOperation
    );
    has_one_outline && has_opaque_fill(node)
}

/// Whether the blend mode of the node asks for a layer around all it draws, where that shows.
pub(super) fn isolates_node(occ: &ResolvedOccurrence<'_>) -> bool {
    let node = occ.node.as_ref();
    match node.blend_mode {
        BlendMode::PassThrough => return false,
        BlendMode::Normal => {}
        _ => return true,
    }
    let mut strokes = visible_strokes(node);
    let blends =
        has_blending_fill(node) || strokes.any(|stroke| !is_plain(stroke.paint.blend_mode));
    if occ.children.is_empty() && !blends {
        return false;
    }
    // On opaque ground only one plain stroke may still draw beside it, once.
    let stays_inside = !has_children(occ) || node.clips_content;
    let strokes_blend_once = visible_strokes(node).count() <= 1
        && visible_strokes(node).all(|stroke| is_plain(stroke.paint.blend_mode));
    let has_effect = has_visible_effect(node, |_| true);
    let is_opaque = covers_its_outline(node) && stays_inside && strokes_blend_once && !has_effect;
    !is_opaque
}

/// Whether the fills and children of a pass-through node share a layer if they reach its round corners.
pub(super) fn isolates_round_clip(ctx: &RecordContext<'_>, occ: &ResolvedOccurrence<'_>) -> bool {
    let node = occ.node.as_ref();
    node.blend_mode == BlendMode::PassThrough
        && node.clips_content
        && is_frame(node)
        && has_round_outline(node)
        // Such fills need what lies below the frame.
        && !has_blending_fill(node)
        && !covers_its_outline(node)
        && shows_children(ctx, occ)
}

/// Whether [`fade_single_draw`] may find that the node needs no layer.
pub(super) fn may_draw_once(occ: &ResolvedOccurrence<'_>) -> bool {
    let node = occ.node.as_ref();
    let paints = node.fills.iter().filter(|fill| is_visible_paint(fill));
    // Figma fades the stroke of a frame and one that is cut to the inside of a shape as a group, and multiplies into the paint of others. Open: no golden shows a lone stroke outside of a shape.
    let has_grouped_stroke =
        visible_strokes(node).any(|stroke| is_frame(node) || stroke.align == StrokeAlign::Inside);
    // An icon looks at the clips around it while it is recorded.
    is_plain(node.blend_mode)
        && !has_grouped_stroke
        && !has_children(occ)
        && node.kind != NodeKind::Icon
        && !has_visible_effect(node, |_| true)
        && paints.count() + visible_strokes(node).count() <= 1
}

/// A stroke whose caps and line are two shapes that overlap.
fn draws_caps_apart(builder: &DisplayListBuilder, cmd: &PaintCmd) -> bool {
    let PaintCmd::StrokePath { path, stroke, .. } = cmd else {
        return false;
    };
    let has_arrows = CapShape::is_head(stroke.cap);
    let is_cut = stroke.align != StrokeAlign::Center && !stroke.open_shape;
    let has_ring = builder
        .path(*path)
        .is_none_or(|path| path.verbs.contains(&PathVerb::Close));
    has_arrows && (is_cut || has_ring)
}

/// Fades the commands from `start` on if all they draw is blended once; `false`, with nothing changed, if not.
pub(super) fn fade_single_draw(
    builder: &mut DisplayListBuilder,
    start: usize,
    opacity: f32,
    node_mode: BlendMode,
) -> bool {
    let mut draws = Vec::new();
    for (at, cmd) in builder.commands.iter().enumerate().skip(start) {
        match cmd {
            PaintCmd::PushClip { .. } | PaintCmd::PopClip => {}
            PaintCmd::FillPath { blend_mode, .. }
            | PaintCmd::StrokePath { blend_mode, .. }
            | PaintCmd::FillBoolean { blend_mode, .. }
            | PaintCmd::StrokeBoolean { blend_mode, .. } => {
                let meets_nothing = node_mode != BlendMode::PassThrough;
                if draws_caps_apart(builder, cmd) || !(meets_nothing || is_plain(*blend_mode)) {
                    return false;
                }
                draws.push(at);
            }
            _ => return false,
        }
    }
    let is_once = match draws[..] {
        [] | [_] => true,
        [first, .., last] => builder.is_one_run(first..last + 1),
    };
    if !is_once {
        return false;
    }
    for at in draws {
        if let Some(
            PaintCmd::FillPath {
                blend_mode,
                opacity: painted,
                ..
            }
            | PaintCmd::StrokePath {
                blend_mode,
                opacity: painted,
                ..
            }
            | PaintCmd::FillBoolean {
                blend_mode,
                opacity: painted,
                ..
            }
            | PaintCmd::StrokeBoolean {
                blend_mode,
                opacity: painted,
                ..
            },
        ) = builder.commands.get_mut(at)
        {
            *painted *= opacity;
            *blend_mode = BlendMode::Normal;
        }
    }
    true
}

pub(super) fn plain_layer() -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: None,
    }
}

#[cfg(test)]
#[path = "isolation_tests.rs"]
mod tests;
