//! What viewers of SVG make of a luminance mask, against what Figma makes of it.

use crate::ir::{ColorRgba, NodeId, NodeRecord, OccurrenceId, Paint, PaintKind};
use crate::layout::resolve_occurrence;
use crate::limits::MAX_AST_DEPTH;
use crate::raster::display_list::record_fills::is_visible_paint;

use super::SvgExportContext;

/// Whether a viewer of SVG gives the colour the same strength: Figma weighs the squares of the channels and counts the alpha twice.
fn is_grey(color: ColorRgba, opacity: f32) -> bool {
    color.r == color.g && color.g == color.b && color.a * opacity >= 1.0
}

fn is_opaque_grey(paint: &Paint) -> bool {
    match &paint.kind {
        PaintKind::Solid { color, .. } => is_grey(*color, paint.opacity),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            stops.iter().all(|stop| is_grey(stop.color, paint.opacity))
        }
        PaintKind::Image { .. }
        | PaintKind::Video { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Custom { .. } => false,
    }
}

impl SvgExportContext<'_> {
    pub(super) fn report_luminance_mask(
        &mut self,
        (mask_occ, mask_src): (&OccurrenceId, &NodeId),
        mask_node: &NodeRecord,
    ) {
        if !self.paints_opaque_greys(mask_occ, mask_src, 0) {
            let message = "a viewer of SVG weighs the colours and the transparency of this luminance mask otherwise than Figma";
            self.report(
                "SvgLuminanceMaskApproximated",
                message.to_owned(),
                mask_node,
            );
        }
    }

    fn paints_opaque_greys(&self, occ: &OccurrenceId, src: &NodeId, depth: usize) -> bool {
        let Some(found) = resolve_occurrence(self.doc, self.resolved, occ, src) else {
            return true;
        };
        let node = found.node.as_ref();
        if !node.visible || node.opacity <= 0.0 {
            return true;
        }
        let strokes = node.strokes.iter().map(|stroke| &stroke.paint);
        let mut paints = node
            .fills
            .iter()
            .chain(strokes)
            .filter(|p| is_visible_paint(p));
        let styles = node.text.iter().flat_map(|text| {
            let runs = text.runs.iter().map(|run| &run.style);
            std::iter::once(&text.default_style).chain(runs)
        });
        let mut inks = styles.filter_map(|style| style.color);
        depth <= MAX_AST_DEPTH
            && inks.all(|ink| is_grey(ink, 1.0))
            && node.opacity >= 1.0
            && paints.all(is_opaque_grey)
            && (found.children.iter())
                .all(|(occ, src)| self.paints_opaque_greys(occ, src, depth + 1))
    }
}
