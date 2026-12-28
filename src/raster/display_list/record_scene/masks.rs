//! What a mask cuts with, where that is not simply its picture.

use crate::ir::{
    BlendMode, ColorRgba, EffectKind, MaskKind, NodeKind, NodeRecord, Paint, PaintKind, StrokeAlign,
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

/// Features beyond a vector mask's plain outline that [`drawn_mask`] renders and SVG export leaves out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DrawnMaskExtras {
    pub strokes: bool,
    pub drop_shadows: bool,
    pub layer_blur: bool,
    pub texture: bool,
}

impl DrawnMaskExtras {
    pub(crate) fn any(self) -> bool {
        self.strokes || self.drop_shadows || self.layer_blur || self.texture
    }

    /// Plain diagnostic sentence naming only the features that are actually present and omitted in SVG.
    pub(crate) fn svg_ignored_message(self) -> Option<String> {
        let mut parts = Vec::with_capacity(4);
        if self.strokes {
            parts.push("strokes");
        }
        if self.drop_shadows {
            parts.push("shadows");
        }
        if self.layer_blur {
            parts.push("blur");
        }
        if self.texture {
            parts.push("texture");
        }
        let joined = match parts.as_slice() {
            [] => return None,
            [a] => (*a).to_owned(),
            [a, b] => format!("{a} and {b}"),
            [init @ .., last] => format!("{} and {last}", init.join(", ")),
        };
        Some(format!(
            "this vector mask also cuts with its {joined}, which the SVG leaves out"
        ))
    }
}

fn effect_cuts_mask(kind: &EffectKind) -> bool {
    matches!(
        kind,
        EffectKind::DropShadow { .. } | EffectKind::LayerBlur { .. }
    ) || crate::ir::ProgressiveBlur::of(kind).is_some_and(|pb| !pb.is_background)
        || crate::ir::active_texture_output_reach(kind) > 0.0
}

/// Which extra features beyond its plain outline make `node` a drawn vector mask.
pub(crate) fn drawn_mask_extras(node: &NodeRecord) -> DrawnMaskExtras {
    let has_fill = has_visible_fill(node);
    let reaches_out = visible_strokes(node).any(|stroke| stroke.align != StrokeAlign::Inside);
    let has_strokes = visible_strokes(node).next().is_some();
    let has_ink = has_fill || has_strokes;
    DrawnMaskExtras {
        strokes: reaches_out || (has_strokes && !has_fill),
        drop_shadows: has_ink
            && has_visible_effect(node, |k| matches!(k, EffectKind::DropShadow { .. })),
        layer_blur: has_ink
            && has_visible_effect(node, |k| {
                matches!(k, EffectKind::LayerBlur { .. })
                    || crate::ir::ProgressiveBlur::of(k).is_some_and(|pb| !pb.is_background)
            }),
        texture: has_ink
            && has_visible_effect(node, |k| crate::ir::active_texture_output_reach(k) > 0.0),
    }
}

/// The node to draw in place of a vector mask that cuts with more than the outline of its fill: strokes, drop shadows, layer blur and unclipped texture count too, and without a fill strokes cut alone.
pub(crate) fn drawn_mask(node: &NodeRecord) -> Option<NodeRecord> {
    if !drawn_mask_extras(node).any() {
        return None;
    }
    let has_fill = has_visible_fill(node);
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
    let effects = node
        .effects
        .iter()
        .filter(|effect| effect_cuts_mask(&effect.kind));
    Some(NodeRecord {
        fills: if has_fill { vec![opaque] } else { Vec::new() },
        strokes,
        effects: effects.cloned().collect(),
        opacity: 1.0,
        blend_mode: BlendMode::PassThrough,
        ..node.clone()
    })
}
