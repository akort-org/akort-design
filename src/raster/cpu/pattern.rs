//! Pattern fills on the CPU.

use tiny_skia::{Mask, Pixmap};

use super::CpuTinySkiaBackend;
use super::images::PaintGeometry;
use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::raster::exact::pattern::CellSpace;
use crate::raster::paint::{FillTarget, fill_with_cells};
use crate::raster::pattern_picture::PatternCell;
use crate::raster::push_diagnostic_dedup_into;

impl CpuTinySkiaBackend<'_> {
    /// Repeats a cell from a point of the node on.
    pub(super) fn fill_pattern(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        geom: PaintGeometry<'_>,
        (cell, start): (&PatternCell, [f64; 2]),
        (blend_mode, opacity): (BlendMode, f32),
    ) -> DesignResult<()> {
        let picture = cell.picture(
            self.eff_scale,
            (self.rounding, self.look),
            self.assets,
            &self.budget,
        )?;
        for diagnostic in picture.diagnostics {
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        let node = (geom.place.to_canvas(), geom.node_size);
        let size = [picture.image.width(), picture.image.height()];
        let Some(space) = CellSpace::new(node, (start, cell.size), picture.scale, size) else {
            return Ok(());
        };
        let mut target = FillTarget {
            pixmap: target,
            shape: geom.shape,
            passes: self.passes,
            is_sharp_rect: geom.is_sharp_rect,
            place: geom.place,
            transform: geom.transform,
            node_size: geom.node_size,
            clip_mask: clip,
            rows: geom.rows,
            gradient: None,
            rounding: self.rounding,
            dither: self.look.dither,
        };
        let space = space.seen_from(geom.place.origin());
        fill_with_cells(&mut target, &picture.image, &space, opacity, blend_mode)
    }
}
