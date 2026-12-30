//! CPU progressive layer and background blur using `exact::progressive_blur`.

use std::ops::{Deref, DerefMut, Range};

use tiny_skia::Pixmap;

use super::backdrop::{BackdropSelection, Layers, Redrawn, Scratch, rows};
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
    sharp_children_read_pad_px, sharp_drawn_bounds, sharp_surface_rect,
};
use crate::raster::exact::lattice::{PictureAxis, PictureCells, Wanted};
use crate::raster::exact::progressive_blur::{
    MAX_PROVEN_RADIUS_TEXELS, ProgressiveAxis, ProgressiveSharpGrid, ProgressiveTable,
    blur_pass_bg_into, blur_pass_layer_into, div_exact, evaluate_texel, prefix_sum_bytes,
    sharp_read_range,
};
use crate::raster::exact::{PASS_COUNT, store};
use crate::raster::push_diagnostic_dedup_into;

struct GuardedVec<T> {
    data: Vec<T>,
    _guard: MemoryReservation,
}

impl<T> Deref for GuardedVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.data
    }
}

impl<T> DerefMut for GuardedVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.data
    }
}

struct GuardedCells {
    cells: PictureCells,
    guard: MemoryReservation,
}

impl GuardedCells {
    fn into_guarded_vec(self) -> GuardedVec<[u8; 4]> {
        GuardedVec {
            data: self.cells.into_cells(),
            _guard: self.guard,
        }
    }
}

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

fn checked_add_all(parts: &[Option<usize>]) -> Option<usize> {
    parts
        .iter()
        .try_fold(0_usize, |acc, &part| acc.checked_add(part?))
}

fn finish_pass_means(sums: &[[u16; 4]], dst: &mut [[u8; 4]]) {
    for (pixel, sum) in dst.iter_mut().zip(sums) {
        *pixel = sum.map(|v| (v / PASS_COUNT as u16) as u8);
    }
}

impl CpuTinySkiaBackend<'_> {
    pub(super) fn budget_overflow_err(&self) -> DesignError {
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        }
    }

    fn alloc_guarded_vec<T: Clone>(&mut self, len: usize, fill: T) -> DesignResult<GuardedVec<T>> {
        let bytes = len
            .checked_mul(size_of::<T>())
            .ok_or_else(|| self.budget_overflow_err())?;
        let guard = self.try_reserve_evicting(bytes)?;
        Ok(GuardedVec {
            data: vec![fill; len],
            _guard: guard,
        })
    }

    fn alloc_guarded_cells(&mut self, axes: &[PictureAxis; 2]) -> DesignResult<GuardedCells> {
        let bytes = PictureCells::cell_bytes(axes).ok_or_else(|| self.budget_overflow_err())?;
        let guard = self.try_reserve_evicting(bytes)?;
        Ok(GuardedCells {
            cells: PictureCells::empty(axes),
            guard,
        })
    }

    fn reserve_checked(&mut self, bytes: Option<usize>) -> DesignResult<MemoryReservation> {
        let bytes = bytes.ok_or_else(|| self.budget_overflow_err())?;
        self.try_reserve_evicting(bytes)
    }

    /// Fills an empty layer at `view` with `range` of `dl` blurred progressively in its own 1024-texel pictures.
    pub(in crate::raster::cpu) fn draw_progressive_blurred_layer<'d>(
        &mut self,
        dl: &'d DisplayList,
        range: Range<usize>,
        layer: &mut Pixmap,
        view: ReplayView,
        spec: ProgressiveBlurSpec,
        memo: &mut super::TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        let corner = view.frame.texel();
        let (width, height) = (layer.width(), layer.height());
        let (top, bottom) = self.surface_rows(view, height).unwrap_or((0, height));
        if width == 0 || top >= bottom {
            return Ok(());
        }
        let _op = crate::perf::op(crate::perf::PaintOp::Blur);
        let texel = |axis: usize, by: u32| {
            // A range cut short at the end of the grid would not hold a step for every pixel.
            corner[axis]
                .checked_add_unsigned(by)
                .ok_or(DesignError::LimitExceeded {
                    limit: "progressive_blur_origin",
                    actual: i64::from(corner[axis]).unsigned_abs() + u64::from(by),
                    max: i32::MAX as u64,
                })
        };
        let seen = [
            corner[0]..texel(0, width)?,
            texel(1, top)?..texel(1, bottom)?,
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
        let _axes_res =
            self.reserve_checked(ProgressiveAxis::estimate_picture_axes_bytes(&seen))?;
        let axes = axis.picture_axes(&seen);
        let max_cells = axes[0].cells.max(axes[1].cells);
        if max_cells > MAX_RENDER_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "progressive_blur_cells_edge",
                actual: u64::from(max_cells),
                max: u64::from(MAX_RENDER_EDGE),
            });
        }
        let _meta_res = self.reserve_checked(checked_add_all(&[
            ProgressiveTable::estimate_bytes(&axes),
            ProgressiveSharpGrid::estimate_bytes(&axis, &seen),
        ]))?;
        let table = ProgressiveTable::new(&axis, &axes);
        let sharp_grid = ProgressiveSharpGrid::new(&axis, &axes, &seen);
        let sharp_pad = sharp_children_read_pad_px(
            dl,
            range.clone(),
            view.canvas_viewport(),
            self.eff_scale,
            self.look.kernel,
        );
        let extent = if sharp_pad != [0, 0] || dl.commands[range.clone()].iter().any(reads_around) {
            Extent::Whole
        } else {
            Extent::Read
        };

        let pass_range = self.passes.range();
        let multi_pass = pass_range.len() > 1;
        let rows_count = (bottom - top) as usize;
        let pixel_count = (width as usize)
            .checked_mul(rows_count)
            .ok_or_else(|| self.budget_overflow_err())?;
        let mut sums = if multi_pass {
            Some(self.alloc_guarded_vec(pixel_count, [PASS_COUNT as u16 / 2; 4])?)
        } else {
            None
        };
        let cell_count = table.size[0]
            .checked_mul(table.size[1])
            .ok_or_else(|| self.budget_overflow_err())?;
        let nz_len = prefix_sum_bytes(table.size)
            .map(|b| b / size_of::<u32>())
            .ok_or_else(|| self.budget_overflow_err())?;
        let sharp_rect = if sharp_grid.any_sharp {
            let sharp_drawn = sharp_drawn_bounds(
                dl,
                range.clone(),
                view.canvas_viewport(),
                (self.eff_scale, self.look.kernel),
                &self.budget,
            )?;
            let rect = sharp_surface_rect(&seen, sharp_pad, sharp_drawn);
            if let Some((_, [sw, sh])) = rect
                && sw.max(sh) > u64::from(MAX_RENDER_EDGE)
            {
                return Err(DesignError::LimitExceeded {
                    limit: "progressive_sharp_edge",
                    actual: sw.max(sh),
                    max: u64::from(MAX_RENDER_EDGE),
                });
            }
            rect.map(|(origin, [sw, sh])| (origin, [sw as u32, sh as u32]))
        } else {
            None
        };
        let stride = table.size[0];
        let rounding = self.rounding;

        for pass in pass_range {
            let mut cells = self.alloc_guarded_cells(&axes)?;
            self.draw_pictures_into(
                &mut cells.cells,
                &axes,
                (view, pass),
                extent,
                Kept::default(),
                &mut |backend, picture, view| {
                    backend.show_rows_of(dl, view, picture.height());
                    backend.replay_part(dl, range.clone(), picture, view, true, memo)
                },
            )?;
            let mut cells = cells.into_guarded_vec();
            let mut p1 = self.alloc_guarded_vec(cell_count, [0_u8; 4])?;
            let mut nz = self.alloc_guarded_vec(nz_len, 0_u32)?;
            blur_pass_layer_into(&cells, &mut p1, &mut nz, &axis, &table, 0, pass, rounding);
            blur_pass_layer_into(&p1, &mut cells, &mut nz, &axis, &table, 1, pass, rounding);
            drop(nz);
            drop(p1);

            let sharp_pass = if sharp_grid.any_sharp_in_pass(pass)
                && let Some((sharp_origin, [sharp_w, sharp_h])) = sharp_rect
            {
                let saved = (self.passes, self.visible_rows.take());
                let sharp_view =
                    view.shifted(sharp_origin[0] - corner[0], sharp_origin[1] - corner[1]);
                let res = (|| -> DesignResult<(Pixmap, MemoryReservation)> {
                    let (mut pix, guard) = self.alloc_pixmap_evicting(sharp_w, sharp_h)?;
                    self.passes = Passes::One(pass);
                    self.show_rows_of(dl, sharp_view, sharp_h);
                    self.replay_part(dl, range.clone(), &mut pix, sharp_view, true, memo)?;
                    Ok((pix, guard))
                })();
                (self.passes, self.visible_rows) = saved;
                Some((sharp_origin, [sharp_w as i32, sharp_h as i32], res?))
            } else {
                None
            };

            let sharp_info = sharp_pass
                .as_ref()
                .map(|(origin, size, (pix, _))| (*origin, *size, pix.data().as_chunks::<4>().0));
            let pixels = layer.data_mut().as_chunks_mut::<4>().0;
            for row in top..bottom {
                let local_row = (row - top) as usize;
                let cy = corner[1].wrapping_add_unsigned(row);
                let out_line = &mut pixels[(row * width) as usize..][..width as usize];
                let sum_offset = local_row * width as usize;
                for col in 0..width as usize {
                    let cx = corner[0].wrapping_add_unsigned(col as u32);
                    let sharp_at = |dx: i32, dy: i32| -> [u8; 4] {
                        let Some((sharp_origin, [sw, sh], sharp_slice)) = sharp_info else {
                            return [0; 4];
                        };
                        let sx = cx + dx - sharp_origin[0];
                        let sy = cy + dy - sharp_origin[1];
                        if sx < 0 || sy < 0 || sx >= sw || sy >= sh {
                            return [0; 4];
                        }
                        sharp_slice[sy as usize * sw as usize + sx as usize]
                    };
                    let color = evaluate_texel(
                        &cells,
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
                    let stored = if color[3] <= 0.0 {
                        [0; 4]
                    } else {
                        color.map(store)
                    };
                    if let Some(sums) = sums.as_deref_mut() {
                        let slot = &mut sums[sum_offset + col];
                        for (acc, byte) in slot.iter_mut().zip(stored) {
                            *acc += u16::from(byte);
                        }
                    } else {
                        out_line[col] = stored;
                    }
                }
            }
        }

        if let Some(sums) = sums {
            let pixels = layer.data_mut().as_chunks_mut::<4>().0;
            let dst = &mut pixels[(top * width) as usize..][..pixel_count];
            finish_pass_means(&sums, dst);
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
        let _axes_res = self.reserve_checked(ProgressiveAxis::estimate_picture_axes_bytes(seen))?;
        let axes = axis.picture_axes(seen);
        let max_cells = axes[0].cells.max(axes[1].cells);
        if max_cells > MAX_RENDER_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "progressive_blur_cells_edge",
                actual: u64::from(max_cells),
                max: u64::from(MAX_RENDER_EDGE),
            });
        }
        let _meta_res = self.reserve_checked(checked_add_all(&[
            ProgressiveTable::estimate_bytes(&axes),
            ProgressiveSharpGrid::estimate_bytes(&axis, seen),
            ProgressiveTable::box_limits_bytes(&axes),
        ]))?;
        let table = ProgressiveTable::new(&axis, &axes);
        let sharp_grid = ProgressiveSharpGrid::new(&axis, &axes, seen);
        let edges = [[glass[0], glass[2]], [glass[1], glass[3]]];
        let limits = ProgressiveTable::box_limits(&axes, edges);
        let lattice = axis.lattice();

        let redrawn = if surfaces.is_in_blur() {
            None
        } else {
            let selection = BackdropSelection::Progressive {
                any_sharp: axis.box_needs_sharp(edges),
            };
            self.redrawn(
                dl,
                view,
                blur,
                glass,
                below,
                [lattice, lattice],
                None,
                selection,
            )?
        };
        let rendered = match redrawn {
            Some(redrawn) => Some(self.progressive_bg_redrawn(
                &redrawn,
                view,
                (&axis, &axes, &table, &limits, &sharp_grid),
                region,
                seen,
            )?),
            None => self.progressive_bg_canvas(
                dl,
                surfaces,
                scratch,
                blur,
                (&axis, &axes, &table, &limits, &sharp_grid),
                region,
                seen,
            )?,
        };
        Ok(rendered.map(|(pixels, res)| (region, pixels, res)))
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn accumulate_bg_pass(
        cells: &[[u8; 4]],
        axis: &ProgressiveAxis,
        axes: &[PictureAxis; 2],
        table: &ProgressiveTable,
        sharp_grid: &ProgressiveSharpGrid,
        sharp_origin: [i32; 2],
        sharp_pix: Option<&Pixmap>,
        seen: &[Range<i32>; 2],
        pass: usize,
        rounding: crate::ir::FigmaRounding,
        is_opaque: bool,
        mut sums: Option<&mut [[u16; 4]]>,
        out: &mut [[u8; 4]],
    ) {
        let stride = table.size[0];
        let width = seen[0].len();
        let sharp_info = sharp_pix.map(|pix| {
            (
                pix.data().as_chunks::<4>().0,
                pix.width() as i32,
                pix.height() as i32,
            )
        });
        for (row, y) in seen[1].clone().enumerate() {
            let row_base = row * width;
            for (col, x) in seen[0].clone().enumerate() {
                let sharp_at = |dx: i32, dy: i32| -> [u8; 4] {
                    let Some((data, sw, sh)) = sharp_info else {
                        return [0; 4];
                    };
                    let sx = (x + dx - sharp_origin[0]).clamp(0, sw - 1) as usize;
                    let sy = (y + dy - sharp_origin[1]).clamp(0, sh - 1) as usize;
                    data[sy * sw as usize + sx]
                };
                let mut color = evaluate_texel(
                    cells,
                    stride,
                    axis,
                    axes,
                    sharp_grid,
                    col,
                    row,
                    [x, y],
                    pass,
                    rounding,
                    sharp_at,
                );
                let stored = if color[3] <= 0.0 {
                    [0; 4]
                } else {
                    if is_opaque {
                        color = weighed_exact(color);
                    }
                    color.map(store)
                };
                let idx = row_base + col;
                if let Some(sums) = sums.as_deref_mut() {
                    for (acc, byte) in sums[idx].iter_mut().zip(stored) {
                        *acc += u16::from(byte);
                    }
                } else {
                    out[idx] = stored;
                }
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn progressive_bg_redrawn(
        &mut self,
        redrawn: &Redrawn,
        view: ReplayView,
        (axis, axes, table, limits, sharp_grid): (
            &ProgressiveAxis,
            &[PictureAxis; 2],
            &ProgressiveTable,
            &[Vec<[[i32; 2]; PASS_COUNT]>; 2],
            &ProgressiveSharpGrid,
        ),
        region: PixelRegion,
        seen: &[Range<i32>; 2],
    ) -> DesignResult<(Pixmap, MemoryReservation)> {
        let edges = redrawn.edges;
        let clip = redrawn.turned.as_ref();
        let pass_range = self.passes.range();
        let multi_pass = pass_range.len() > 1;
        let (mut pixels, res) = self.alloc_pixmap_evicting(region.width(), region.height())?;
        let pixel_count = (region.width() as usize)
            .checked_mul(region.height() as usize)
            .ok_or_else(|| self.budget_overflow_err())?;
        let mut sums = if multi_pass {
            Some(self.alloc_guarded_vec(pixel_count, [PASS_COUNT as u16 / 2; 4])?)
        } else {
            None
        };
        let cell_bytes =
            PictureCells::cell_bytes(axes).ok_or_else(|| self.budget_overflow_err())?;
        let cell_count = table.size[0]
            .checked_mul(table.size[1])
            .ok_or_else(|| self.budget_overflow_err())?;
        let nz_len = prefix_sum_bytes(table.size)
            .map(|b| b / size_of::<u32>())
            .ok_or_else(|| self.budget_overflow_err())?;
        let [rx0, rx1] = sharp_read_range(&seen[0]);
        let [ry0, ry1] = sharp_read_range(&seen[1]);
        let sharp_origin = [rx0 as i32, ry0 as i32];
        let sharp_w = (rx1 - rx0) as u32;
        let sharp_h = (ry1 - ry0) as u32;
        let pad_x = (i64::from(seen[0].start) - rx0) as i32;
        let pad_y = (i64::from(seen[1].start) - ry0) as i32;
        let rounding = self.rounding;
        let is_opaque = !redrawn.shows_beyond;

        for pass in pass_range {
            let mut cells = self.alloc_guarded_cells(axes)?;
            if redrawn.shows_beyond && !redrawn.backdrop.beyond.commands.is_empty() {
                let kept = Kept {
                    wanted: Wanted::Border(edges),
                    below: None,
                };
                self.backdrop_cells_into(
                    &mut cells.cells,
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
                &mut cells.cells,
                clip,
                &redrawn.backdrop.below,
                axes,
                (view, pass),
                kept,
            )?;
            if let Some(list) = &redrawn.backdrop.inside {
                let snap_guard = self.try_reserve_evicting(cell_bytes)?;
                let below_snap = cells.cells.clone();
                let kept = Kept {
                    wanted: Wanted::Within(edges),
                    below: Some(&below_snap),
                };
                self.backdrop_cells_into(&mut cells.cells, clip, list, axes, (view, pass), kept)?;
                drop(below_snap);
                drop(snap_guard);
            }

            let mut cells = cells.into_guarded_vec();
            let mut p1 = self.alloc_guarded_vec(cell_count, [0_u8; 4])?;
            if redrawn.shows_beyond {
                blur_pass_bg_into(&cells, &mut p1, axis, table, limits, 0, pass, rounding);
                blur_pass_bg_into(&p1, &mut cells, axis, table, limits, 1, pass, rounding);
            } else {
                let mut nz = self.alloc_guarded_vec(nz_len, 0_u32)?;
                blur_pass_layer_into(&cells, &mut p1, &mut nz, axis, table, 0, pass, rounding);
                blur_pass_layer_into(&p1, &mut cells, &mut nz, axis, table, 1, pass, rounding);
                drop(nz);
            }
            drop(p1);

            let sharp_pass = if sharp_grid.any_sharp_in_pass(pass) {
                let saved = (self.passes, self.visible_rows.take());
                let strokes = std::mem::take(&mut self.stroke_cache);
                let stroke_bytes = std::mem::take(&mut self.stroke_cache_bytes);
                let boolean = self.boolean_cache.take();
                let (left, top) = region.origin();
                let sharp_view = view.shifted(left - pad_x, top - pad_y);
                let draw_res = (|| -> DesignResult<(Pixmap, MemoryReservation)> {
                    let (mut pix, guard) = self.alloc_pixmap_evicting(sharp_w, sharp_h)?;
                    self.passes = Passes::One(pass);
                    self.replay_in_box(&redrawn.backdrop.below, clip, &mut pix, sharp_view)?;
                    if let Some(list) = &redrawn.backdrop.inside {
                        self.replay_in_box(list, clip, &mut pix, sharp_view)?;
                    }
                    Ok((pix, guard))
                })();
                (self.passes, self.visible_rows) = saved;
                (self.stroke_cache, self.stroke_cache_bytes) = (strokes, stroke_bytes);
                self.boolean_cache = boolean;
                Some(draw_res?)
            } else {
                None
            };

            let out = pixels.data_mut().as_chunks_mut::<4>().0;
            Self::accumulate_bg_pass(
                &cells,
                axis,
                axes,
                table,
                sharp_grid,
                sharp_origin,
                sharp_pass.as_ref().map(|(pix, _)| pix),
                seen,
                pass,
                rounding,
                is_opaque,
                sums.as_deref_mut(),
                out,
            );
        }

        if let Some(sums) = sums {
            finish_pass_means(&sums, pixels.data_mut().as_chunks_mut::<4>().0);
        }
        Ok((pixels, res))
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn progressive_bg_canvas(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        blur: &ResolvedBgBlur,
        (axis, axes, table, limits, sharp_grid): (
            &ProgressiveAxis,
            &[PictureAxis; 2],
            &ProgressiveTable,
            &[Vec<[[i32; 2]; PASS_COUNT]>; 2],
            &ProgressiveSharpGrid,
        ),
        out_region: PixelRegion,
        seen: &[Range<i32>; 2],
    ) -> DesignResult<Option<(Pixmap, MemoryReservation)>> {
        let view = surfaces.view();
        let corner = view.frame.texel();
        let Some(held) = super::backdrop::seen_surfaces_held(surfaces, scratch) else {
            return Ok(None);
        };
        let _coords_res = self.reserve_checked(ProgressiveTable::canvas_samples_bytes(axes))?;
        let (coords, mut reads) = ProgressiveTable::canvas_samples(axis, axes, &held);
        if sharp_grid.any_sharp {
            for dim in 0..2 {
                let [r_lo, r_hi] = sharp_read_range(&seen[dim]);
                let s_lo = r_lo.max(i64::from(held[dim].start)) as i32;
                let s_hi = r_hi.min(i64::from(held[dim].end)) as i32;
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
        let cell_count = cw
            .checked_mul(ch)
            .ok_or_else(|| self.budget_overflow_err())?;
        let mut src = self.alloc_guarded_vec(cell_count, [0_u8; 4])?;
        let canvas_data = canvas_pix.data().as_chunks::<4>().0;
        let [ox, oy] = [reads[0].start, reads[1].start];
        let [sw, sh] = [size[0] as i32, size[1] as i32];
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
        let sharp_canvas = if sharp_grid.any_sharp {
            Some((canvas_pix, canvas_res))
        } else {
            drop(canvas_pix);
            drop(canvas_res);
            None
        };

        let pass_range = self.passes.range();
        let multi_pass = pass_range.len() > 1;
        let (mut pixels, res) =
            self.alloc_pixmap_evicting(out_region.width(), out_region.height())?;
        let pixel_count = (out_region.width() as usize)
            .checked_mul(out_region.height() as usize)
            .ok_or_else(|| self.budget_overflow_err())?;
        let mut sums = if multi_pass {
            Some(self.alloc_guarded_vec(pixel_count, [PASS_COUNT as u16 / 2; 4])?)
        } else {
            None
        };
        let mut p1 = self.alloc_guarded_vec(cell_count, [0_u8; 4])?;
        let mut out_buf = if multi_pass {
            Some(self.alloc_guarded_vec(cell_count, [0_u8; 4])?)
        } else {
            None
        };
        let mut nz = if !blur.is_upright {
            let nz_len = prefix_sum_bytes(table.size)
                .map(|b| b / size_of::<u32>())
                .ok_or_else(|| self.budget_overflow_err())?;
            Some(self.alloc_guarded_vec(nz_len, 0_u32)?)
        } else {
            None
        };
        let rounding = self.rounding;
        let is_opaque = page.is_weighed_by_alpha();

        for pass in pass_range {
            let blurred: &[[u8; 4]] = if let Some(out_cells) = out_buf.as_deref_mut() {
                if let Some(nz) = nz.as_deref_mut() {
                    blur_pass_layer_into(&src, &mut p1, nz, axis, table, 0, pass, rounding);
                    blur_pass_layer_into(&p1, out_cells, nz, axis, table, 1, pass, rounding);
                } else {
                    blur_pass_bg_into(&src, &mut p1, axis, table, limits, 0, pass, rounding);
                    blur_pass_bg_into(&p1, out_cells, axis, table, limits, 1, pass, rounding);
                }
                out_cells
            } else {
                if let Some(nz) = nz.as_deref_mut() {
                    blur_pass_layer_into(&src, &mut p1, nz, axis, table, 0, pass, rounding);
                    blur_pass_layer_into(&p1, &mut src, nz, axis, table, 1, pass, rounding);
                } else {
                    blur_pass_bg_into(&src, &mut p1, axis, table, limits, 0, pass, rounding);
                    blur_pass_bg_into(&p1, &mut src, axis, table, limits, 1, pass, rounding);
                }
                &src
            };
            let out_pixels = pixels.data_mut().as_chunks_mut::<4>().0;
            Self::accumulate_bg_pass(
                blurred,
                axis,
                axes,
                table,
                sharp_grid,
                [ox, oy],
                sharp_canvas.as_ref().map(|(pix, _)| pix),
                seen,
                pass,
                rounding,
                is_opaque,
                sums.as_deref_mut(),
                out_pixels,
            );
        }

        drop(nz);
        drop(out_buf);
        drop(p1);
        drop(src);
        drop(sharp_canvas);
        if let Some(sums) = sums {
            finish_pass_means(&sums, pixels.data_mut().as_chunks_mut::<4>().0);
        }
        Ok(Some((pixels, res)))
    }
}

#[cfg(test)]
#[path = "progressive_tests.rs"]
mod tests;
