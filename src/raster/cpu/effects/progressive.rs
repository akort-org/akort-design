//! CPU progressive layer and background blur using `exact::progressive_blur`.

use std::ops::Range;

use tiny_skia::Pixmap;

use super::backdrop::{Layers, Redrawn, Scratch, rows};
use super::picture::{Extent, Kept, reads_around};
use super::{CpuTinySkiaBackend, PixelRegion, ResolvedBgBlur};
use crate::error::{DesignError, DesignResult};
use crate::limits::{MAX_RENDER_EDGE, MemoryReservation};
use crate::raster::coverage::Passes;
use crate::raster::cpu::ReplayView;
use crate::raster::cpu::compositing::SurfaceStack;
use crate::raster::display_list::{DisplayList, ProgressiveBlurSpec};
use crate::raster::effects::{
    CanvasPage, progressive_axis_from_spec, progressive_radius_cap_diagnostic,
};
use crate::raster::exact::lattice::{PictureAxis, PictureCells, Wanted};
use crate::raster::exact::progressive_blur::{
    MAX_PROVEN_RADIUS_TEXELS, ProgressiveSharpGrid, ProgressiveTable, blur_bg_cells,
    blur_layer_cells, div_exact, evaluate_texel,
};
use crate::raster::exact::store;
use crate::raster::push_diagnostic_dedup_into;

fn weighed_exact(color: [f32; 4]) -> [f32; 4] {
    let alpha = color[3];
    if alpha <= 0.0 || alpha >= 1.0 {
        return color;
    }
    [
        div_exact(color[0].min(alpha), alpha),
        div_exact(color[1].min(alpha), alpha),
        div_exact(color[2].min(alpha), alpha),
        1.0,
    ]
}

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
        if axis.rc_max > MAX_PROVEN_RADIUS_TEXELS {
            push_diagnostic_dedup_into(&mut self.diagnostics, progressive_radius_cap_diagnostic());
        }
        let axes = axis.picture_axes(&seen);
        let max_cells = axes[0].cells.max(axes[1].cells);
        if max_cells > MAX_RENDER_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "progressive_blur_cells_edge",
                actual: u64::from(max_cells),
                max: u64::from(MAX_RENDER_EDGE),
            });
        }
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

    /// Progressive background blur over `region` (`seen` in canvas texels); mirrors GPU `progressive_bg` bit-for-bit.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn progressive_blurred_backdrop(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        blur: &ResolvedBgBlur,
        spec: ProgressiveBlurSpec,
        (below, _in_layer): (usize, bool),
        glass: [f64; 4],
        region: PixelRegion,
        seen: &[Range<i32>; 2],
    ) -> DesignResult<Option<(PixelRegion, Pixmap, MemoryReservation)>> {
        let view = surfaces.view();
        let axis = progressive_axis_from_spec(
            view.canvas_viewport(),
            spec,
            self.eff_scale,
            self.look.kernel,
        );
        if axis.rc_max > MAX_PROVEN_RADIUS_TEXELS {
            push_diagnostic_dedup_into(&mut self.diagnostics, progressive_radius_cap_diagnostic());
        }
        let axes = axis.picture_axes(seen);
        let max_cells = axes[0].cells.max(axes[1].cells);
        if max_cells > MAX_RENDER_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "progressive_blur_cells_edge",
                actual: u64::from(max_cells),
                max: u64::from(MAX_RENDER_EDGE),
            });
        }
        let table = ProgressiveTable::new(&axis, &axes);
        let sharp_grid = ProgressiveSharpGrid::new(&axis, &axes, seen);
        let edges = [[glass[0], glass[2]], [glass[1], glass[3]]];
        let limits = ProgressiveTable::box_limits(&axes, edges);
        let lattice = axis.lattice();

        let redrawn = if surfaces.is_in_blur() {
            None
        } else {
            self.redrawn(dl, view, blur, glass, below, [lattice, lattice])?
        };
        let (blurred, sharp_origin, sharp_passes, _sharp_guards, is_opaque) = match redrawn {
            Some(redrawn) => self.progressive_bg_redrawn(
                &redrawn,
                view,
                (&axis, &axes, &table, &limits, &sharp_grid),
                region,
                seen,
            )?,
            None => {
                let Some(canvas) = self.progressive_bg_canvas(
                    dl,
                    surfaces,
                    scratch,
                    blur,
                    (&axis, &axes, &table, &limits, &sharp_grid),
                    seen,
                )?
                else {
                    return Ok(None);
                };
                canvas
            }
        };

        let (mut pixels, res) = self.alloc_pixmap_evicting(region.width(), region.height())?;
        let stride = table.size[0];
        let (passes, rounding) = (self.passes, self.rounding);
        let start_pass = passes.range().start;
        let width = pixels.width() as usize;
        let out = pixels.data_mut().as_chunks_mut::<4>().0;
        for ((row, y), out_row) in (0..).zip(seen[1].clone()).zip(out.chunks_exact_mut(width)) {
            for ((col, x), pixel) in (0..).zip(seen[0].clone()).zip(out_row) {
                *pixel = passes.mean(|pass| {
                    let p_idx = pass - start_pass;
                    let sharp_at = |dx: i32, dy: i32| -> [u8; 4] {
                        let pix = &sharp_passes[p_idx];
                        let (sw, sh) = (pix.width() as i32, pix.height() as i32);
                        let sx = (x + dx - sharp_origin[0]).clamp(0, sw - 1) as usize;
                        let sy = (y + dy - sharp_origin[1]).clamp(0, sh - 1) as usize;
                        pix.data().as_chunks::<4>().0[sy * sw as usize + sx]
                    };
                    let mut color = evaluate_texel(
                        &blurred[p_idx],
                        stride,
                        &axis,
                        &axes,
                        &sharp_grid,
                        col,
                        row,
                        [x, y],
                        pass,
                        rounding,
                        sharp_at,
                    );
                    if color[3] <= 0.0 {
                        return [0; 4];
                    }
                    if is_opaque {
                        color = weighed_exact(color);
                    }
                    color.map(store)
                });
            }
        }
        Ok(Some((region, pixels, res)))
    }

    #[allow(clippy::type_complexity)]
    fn progressive_bg_redrawn(
        &mut self,
        redrawn: &Redrawn,
        view: ReplayView,
        (axis, axes, table, limits, sharp_grid): (
            &crate::raster::exact::progressive_blur::ProgressiveAxis,
            &[PictureAxis; 2],
            &ProgressiveTable,
            &[Vec<[[i32; 2]; crate::raster::exact::PASS_COUNT]>; 2],
            &ProgressiveSharpGrid,
        ),
        region: PixelRegion,
        seen: &[Range<i32>; 2],
    ) -> DesignResult<(
        Vec<Vec<[u8; 4]>>,
        [i32; 2],
        Vec<Pixmap>,
        Vec<MemoryReservation>,
        bool,
    )> {
        let edges = redrawn.edges;
        let clip = redrawn.turned.as_ref();
        let pass_count = self.passes.range().len();
        let _cells_res = self.try_reserve_evicting(PictureCells::bytes(axes) * pass_count)?;
        let mut blurred = Vec::with_capacity(pass_count);
        for pass in self.passes.range() {
            let mut cells = PictureCells::empty(axes);
            if redrawn.shows_beyond && !redrawn.backdrop.beyond.commands.is_empty() {
                let kept = Kept {
                    wanted: Wanted::Border(edges),
                    below: None,
                };
                self.backdrop_cells_into(
                    &mut cells,
                    None,
                    &redrawn.backdrop.beyond,
                    axes,
                    (view, pass),
                    kept,
                )?;
            }
            let kept = Kept {
                wanted: Wanted::Within(edges),
                below: None,
            };
            self.backdrop_cells_into(
                &mut cells,
                clip,
                &redrawn.backdrop.below,
                axes,
                (view, pass),
                kept,
            )?;
            if let Some(list) = &redrawn.backdrop.inside {
                let below_snap = cells.clone();
                let kept = Kept {
                    wanted: Wanted::Within(edges),
                    below: Some(&below_snap),
                };
                self.backdrop_cells_into(&mut cells, clip, list, axes, (view, pass), kept)?;
            }
            let out = if redrawn.shows_beyond {
                blur_bg_cells(cells.cells(), axis, table, limits, pass, self.rounding)
            } else {
                blur_layer_cells(cells.cells(), axis, table, pass, self.rounding)
            };
            blurred.push(out);
        }

        let sharp_origin = [seen[0].start - 1, seen[1].start - 1];
        let mut sharp_passes = Vec::new();
        let mut sharp_guards = Vec::new();
        if sharp_grid.any_sharp {
            let sharp_w = region.width() + 2;
            let sharp_h = region.height() + 2;
            let saved = (self.passes, self.visible_rows.take());
            let strokes = std::mem::take(&mut self.stroke_cache);
            let stroke_bytes = std::mem::take(&mut self.stroke_cache_bytes);
            let boolean = self.boolean_cache.take();
            let (left, top) = region.origin();
            let sharp_view = view.shifted(left - 1, top - 1);
            let mut draw_sharp = || -> DesignResult<()> {
                for pass in saved.0.range() {
                    let (mut pix, res) = self.alloc_pixmap_evicting(sharp_w, sharp_h)?;
                    self.passes = Passes::One(pass);
                    self.replay_in_box(&redrawn.backdrop.below, clip, &mut pix, sharp_view)?;
                    if let Some(list) = &redrawn.backdrop.inside {
                        self.replay_in_box(list, clip, &mut pix, sharp_view)?;
                    }
                    sharp_passes.push(pix);
                    sharp_guards.push(res);
                }
                Ok(())
            };
            let result = draw_sharp();
            (self.passes, self.visible_rows) = saved;
            (self.stroke_cache, self.stroke_cache_bytes) = (strokes, stroke_bytes);
            self.boolean_cache = boolean;
            result?;
        }
        Ok((
            blurred,
            sharp_origin,
            sharp_passes,
            sharp_guards,
            !redrawn.shows_beyond,
        ))
    }

    #[allow(clippy::type_complexity)]
    fn progressive_bg_canvas(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        blur: &ResolvedBgBlur,
        (axis, axes, table, limits, sharp_grid): (
            &crate::raster::exact::progressive_blur::ProgressiveAxis,
            &[PictureAxis; 2],
            &ProgressiveTable,
            &[Vec<[[i32; 2]; crate::raster::exact::PASS_COUNT]>; 2],
            &ProgressiveSharpGrid,
        ),
        seen: &[Range<i32>; 2],
    ) -> DesignResult<
        Option<(
            Vec<Vec<[u8; 4]>>,
            [i32; 2],
            Vec<Pixmap>,
            Vec<MemoryReservation>,
            bool,
        )>,
    > {
        let view = surfaces.view();
        let corner = view.frame.texel();
        let (width, height) = surfaces.size();
        let held = [
            corner[0]..corner[0].saturating_add_unsigned(width),
            corner[1]..corner[1].saturating_add_unsigned(height),
        ];
        let (coords, mut reads) = ProgressiveTable::canvas_samples(axis, axes, &held);
        if sharp_grid.any_sharp {
            for dim in 0..2 {
                let s_lo = (seen[dim].start - 1).max(held[dim].start);
                let s_hi = (seen[dim].end + 1).min(held[dim].end);
                if reads[dim].is_empty() {
                    reads[dim] = s_lo..s_hi.max(s_lo);
                } else {
                    reads[dim] = reads[dim].start.min(s_lo)..reads[dim].end.max(s_hi);
                }
            }
        }
        if reads.iter().any(|r| r.is_empty()) {
            return Ok(None);
        }
        let region = PixelRegion {
            min_x: i64::from(reads[0].start) - i64::from(corner[0]),
            min_y: i64::from(reads[1].start) - i64::from(corner[1]),
            max_x: i64::from(reads[0].end) - i64::from(corner[0]),
            max_y: i64::from(reads[1].end) - i64::from(corner[1]),
        };
        let (underlay, page) = if surfaces.is_in_blur() {
            (None, CanvasPage::Translucent)
        } else {
            let underlay = dl.underlay.as_deref();
            (underlay, CanvasPage::of(underlay))
        };
        let (left, top) = region.origin();
        let cview = view.shifted(left, top);
        let (x, y) = cview.roi_offset;
        let mut open = surfaces.seen_surfaces();
        if let (Some(innermost), Some((pixels, part))) = (open.last_mut(), scratch) {
            innermost.pixels = pixels;
            innermost.origin[0] += part.min_x;
            innermost.origin[1] += part.min_y;
        }
        let size = [region.width(), region.height()];
        let layers = Layers::new(&open, [x as i64, y as i64], size)?;
        let (mut canvas_pix, canvas_res) = self.ground(underlay, cview, size)?;
        for (ry, row) in rows(&mut canvas_pix, size[0] as usize) {
            layers.lay_over(row, ry);
        }

        let [cw, ch] = table.size;
        let pass_count = self.passes.range().len();
        let _cells_res = self.try_reserve_evicting(PictureCells::bytes(axes) * (pass_count + 1))?;
        let canvas_data = canvas_pix.data().as_chunks::<4>().0;
        let [ox, oy] = [reads[0].start, reads[1].start];
        let [sw, sh] = [size[0] as i32, size[1] as i32];
        let mut src = vec![[0_u8; 4]; cw * ch];
        for cy in 0..ch {
            let ty = coords[1][cy];
            if ty == i32::MIN {
                continue;
            }
            let ly = ty - oy;
            if ly < 0 || ly >= sh {
                continue;
            }
            let row_base = ly as usize * sw as usize;
            for cx in 0..cw {
                let tx = coords[0][cx];
                if tx == i32::MIN {
                    continue;
                }
                let lx = tx - ox;
                if lx >= 0 && lx < sw {
                    src[cy * cw + cx] = canvas_data[row_base + lx as usize];
                }
            }
        }

        let mut blurred = Vec::with_capacity(pass_count);
        for pass in self.passes.range() {
            let out = if blur.is_upright {
                blur_bg_cells(&src, axis, table, limits, pass, self.rounding)
            } else {
                blur_layer_cells(&src, axis, table, pass, self.rounding)
            };
            blurred.push(out);
        }

        let mut sharp_passes = Vec::new();
        let mut sharp_guards = Vec::new();
        if sharp_grid.any_sharp {
            for idx in 0..pass_count {
                if idx + 1 == pass_count {
                    sharp_passes.push(canvas_pix);
                    sharp_guards.push(canvas_res);
                    break;
                }
                sharp_passes.push(canvas_pix.clone());
            }
        }
        Ok(Some((
            blurred,
            [ox, oy],
            sharp_passes,
            sharp_guards,
            page.is_weighed_by_alpha(),
        )))
    }
}
