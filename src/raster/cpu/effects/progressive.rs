//! CPU progressive layer blur (and background blur in step 4) using `exact::progressive_blur`.

use std::ops::Range;

use tiny_skia::Pixmap;

use super::CpuTinySkiaBackend;
use super::picture::{Extent, Kept, reads_around};
use crate::error::DesignResult;
use crate::raster::coverage::Passes;
use crate::raster::cpu::ReplayView;
use crate::raster::display_list::{DisplayList, ProgressiveBlurSpec};
use crate::raster::effects::progressive_axis_from_spec;
use crate::raster::exact::lattice::PictureCells;
use crate::raster::exact::progressive_blur::{
    ProgressiveSharpGrid, ProgressiveTable, blur_layer_cells, evaluate_texel,
};
use crate::raster::exact::store;

impl CpuTinySkiaBackend<'_> {
    /// Fills an empty layer at `view` with `range` of `dl` blurred progressively in its own 1024-texel pictures.
    pub(in crate::raster::cpu) fn draw_progressive_blurred_layer(
        &mut self,
        dl: &DisplayList,
        range: Range<usize>,
        layer: &mut Pixmap,
        view: ReplayView,
        spec: ProgressiveBlurSpec,
    ) -> DesignResult<()> {
        let corner = view.frame.texel();
        let (width, height) = (layer.width(), layer.height());
        let (top, bottom) = self.surface_rows(view, height).unwrap_or((0, height));
        if width == 0 || top >= bottom {
            return Ok(());
        }
        let seen = [
            corner[0]..corner[0].saturating_add_unsigned(width),
            corner[1].saturating_add_unsigned(top)..corner[1].saturating_add_unsigned(bottom),
        ];
        let axis = progressive_axis_from_spec(
            view.canvas_viewport(),
            spec,
            self.eff_scale,
            self.look.kernel,
        );
        let axes = axis.picture_axes(&seen);
        let table = ProgressiveTable::new(&axis, &axes);
        let sharp_grid = ProgressiveSharpGrid::new(&axis, &axes, &seen);
        let extent = if dl.commands[range.clone()].iter().any(reads_around) {
            Extent::Whole
        } else {
            Extent::Read
        };
        let pass_count = self.passes.range().len();
        let _cells_res = self.try_reserve_evicting(PictureCells::bytes(&axes) * pass_count)?;

        let mut blurred = Vec::with_capacity(pass_count);
        for pass in self.passes.range() {
            let cells = self.draw_pictures(
                &axes,
                (view, pass),
                extent,
                Kept::default(),
                &mut |backend, picture, view| {
                    backend.show_rows_of(dl, view, picture.height());
                    backend.replay_part(dl, range.clone(), picture, view, true)
                },
            )?;
            blurred.push(blur_layer_cells(
                cells.cells(),
                &axis,
                &table,
                pass,
                self.rounding,
            ));
        }

        let sharp_w = width + 2;
        let sharp_h = (bottom - top) + 2;
        let mut sharp_passes = Vec::new();
        let mut _sharp_guards = Vec::new();
        if sharp_grid.any_sharp {
            let saved = (self.passes, self.visible_rows.take());
            let sharp_view = view.shifted(-1, top as i32 - 1);
            let mut draw_sharp = || -> DesignResult<()> {
                for pass in saved.0.range() {
                    let (mut pix, res) = self.alloc_pixmap_evicting(sharp_w, sharp_h)?;
                    self.passes = Passes::One(pass);
                    self.show_rows_of(dl, sharp_view, sharp_h);
                    self.replay_part(dl, range.clone(), &mut pix, sharp_view, true)?;
                    sharp_passes.push(pix);
                    _sharp_guards.push(res);
                }
                Ok(())
            };
            let result = draw_sharp();
            (self.passes, self.visible_rows) = saved;
            result?;
        }

        let stride = table.size[0];
        let (passes, rounding) = (self.passes, self.rounding);
        let start_pass = passes.range().start;
        let pixels = layer.data_mut().as_chunks_mut::<4>().0;
        for row in top..bottom {
            let local_row = (row - top) as usize;
            let line = &mut pixels[(row * width) as usize..][..width as usize];
            let cy = corner[1].wrapping_add_unsigned(row);
            for (col, pixel) in line.iter_mut().enumerate() {
                let cx = corner[0].wrapping_add_unsigned(col as u32);
                *pixel = passes.mean(|pass| {
                    let p_idx = pass - start_pass;
                    let sharp_at = |dx: i32, dy: i32| -> [u8; 4] {
                        let sx = (col as i32 + 1 + dx) as usize;
                        let sy = (local_row as i32 + 1 + dy) as usize;
                        sharp_passes[p_idx].data().as_chunks::<4>().0[sy * sharp_w as usize + sx]
                    };
                    let color = evaluate_texel(
                        &blurred[p_idx],
                        stride,
                        &axis,
                        &axes,
                        &sharp_grid,
                        col,
                        local_row,
                        [cx, cy],
                        pass,
                        rounding,
                        sharp_at,
                    );
                    if color[3] <= 0.0 {
                        return [0; 4];
                    }
                    color.map(store)
                });
            }
        }
        Ok(())
    }
}
