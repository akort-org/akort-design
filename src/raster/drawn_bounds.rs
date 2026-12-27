//! All that a node may draw, for the layer that collects it.

use crate::ir::{
    AkDesignDocument, BlurKernel, EffectKind, NodeKind, NodeRecord, ResolvedView, Transform2D,
};
use crate::layout::ResolvedOccurrence;
use crate::layout::bounds::stroked_box;

use super::display_list::record_scene::painted_spread;
use super::display_list::record_text::ink_bounds::text_ink_bounds;
use super::shadow_box::{Extent, Throw};

/// The two cells by which a lattice widens a blur, as in `lattice_blur_px`.
const CELLS: f64 = 1.0 + 3.0 / 32.0;

/// How far a blur reaches in the widest look, because a list does not know in which it will be drawn.
fn widest_blur(radius: f32) -> f64 {
    let radius = if radius.is_finite() {
        radius.max(0.0)
    } else {
        0.0
    };
    f64::from(BlurKernel::Gaussian.reach(radius)) * CELLS
}

/// The box of a node; that of a text joined with its stored ink, or grown by its font size where the ink is unknown.
pub(super) fn drawn_ink(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    w: f32,
    h: f32,
) -> [f32; 4] {
    if occ.node.kind != NodeKind::Text {
        return [0.0, 0.0, w, h];
    }
    if let Some(ink) = text_ink_bounds(doc, resolved, occ, w, h) {
        return [
            ink.left().min(0.0),
            ink.top().min(0.0),
            ink.right().max(w),
            ink.bottom().max(h),
        ];
    }
    let reach = occ.node.text.as_ref().map_or(0.0, |text| {
        let runs = text.runs.iter().map(|run| run.style.font_size);
        runs.fold(text.default_style.font_size, f32::max)
    });
    [-reach, -reach, w + reach, h + reach]
}

/// `(x, y, w, h)` in the scene of a node that fills `ink` (left, top, right, bottom in its own space) and of the `(x, y, w, h)` below it, with its shadows and its blur; not finite when that is unknown.
///
/// A node that does not clip casts one shadow with all that lies below it.
pub(super) fn drawn_bounds(
    node: &NodeRecord,
    transform: Transform2D,
    ink: [f32; 4],
    below: &[(f32, f32, f32, f32)],
) -> (f32, f32, f32, f32) {
    // Every outline may have acute corners here, those of glyphs too.
    let own = stroked_box(node, ink, true).map(f64::from);
    let below = if node.clips_content { &[] } else { below };
    let content = below.iter().fold(Extent::Empty, |all, &(x, y, w, h)| {
        let [x, y, w, h] = [x, y, w, h].map(f64::from);
        all.union(Extent::known([x, y, x + w, y + h]))
    });
    let mut all = Extent::exact(&transform, own).union(content);
    let mut layer_blur = 0.0_f64;
    let mut tex_reach_x = 0.0_f64;
    let mut tex_reach_y = 0.0_f64;
    for effect in node.effects.iter().filter(|effect| effect.visible) {
        match &effect.kind {
            EffectKind::DropShadow {
                offset_x,
                offset_y,
                radius,
                spread,
                ..
            } => {
                let length = |v: f32| if v.is_finite() { f64::from(v) } else { 0.0 };
                let throw = Throw {
                    offset: [length(*offset_x), length(*offset_y)],
                    blur: widest_blur(*radius),
                    spread: length(painted_spread(node, *spread)),
                };
                all = all
                    .union(throw.of_outline(&transform, own))
                    .union(throw.of(content));
            }
            EffectKind::LayerBlur { radius } => layer_blur = layer_blur.max(widest_blur(*radius)),
            EffectKind::Exotic { .. } => {
                if let Some(pb) = crate::ir::ProgressiveBlur::of(&effect.kind)
                    && !pb.is_background
                {
                    layer_blur =
                        layer_blur.max(widest_blur(pb.max_radius()) * std::f64::consts::SQRT_2);
                }
                let [tx, ty] = crate::ir::active_texture_output_reach_xy(&effect.kind, transform);
                tex_reach_x += tx;
                tex_reach_y += ty;
            }
            EffectKind::InnerShadow { .. } | EffectKind::BackgroundBlur { .. } => {}
        }
    }
    let gx = layer_blur + tex_reach_x;
    let gy = layer_blur + tex_reach_y;
    match all {
        Extent::Known([x0, y0, x1, y1]) => {
            let [x0, y0, x1, y1] = [x0 - gx, y0 - gy, x1 + gx, y1 + gy];
            let [x, y, w, h] = [x0, y0, x1 - x0, y1 - y0].map(|v| v as f32);
            (x, y, w, h)
        }
        Extent::Empty | Extent::Unknown => (f32::NAN, f32::NAN, f32::NAN, f32::NAN),
    }
}
