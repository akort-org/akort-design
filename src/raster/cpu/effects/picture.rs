//! Draws something once more in the pictures of `exact::lattice`, which Figma blurs.

use std::ops::Range;

use tiny_skia::{Pixmap, Transform};

use super::{CanvasFrame, CpuTinySkiaBackend};
use crate::engine::render_pool::for_row_chunks;
use crate::error::{DesignError, DesignResult};
use crate::raster::coverage::Passes;
use crate::raster::cpu::ReplayView;
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::exact::lattice::{CanvasStep, Lattice, PictureAxis, PictureCells, Wanted};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::progressive_blur::MAX_BLUR_WORKERS;
use crate::raster::exact::{PASS_COUNT, store_dithered};

/// Texels of all passes that are worth a thread of their own.
const TEXELS_PER_WORKER: usize = 1 << 15;

/// Where the texels of a canvas read the cells of two axes.
pub(super) fn steps_of(axes: &[PictureAxis; 2]) -> [&[CanvasStep]; 2] {
    axes.each_ref().map(|axis| axis.steps.as_slice())
}

/// The part of a picture that a surface holds: what its cells read, or all of it if something that is drawn reads other texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Extent {
    Read,
    Whole,
}

/// The cells that are wanted, and those that they are laid over.
#[derive(Clone, Copy, Default)]
pub(super) struct Kept<'c> {
    pub(super) wanted: Wanted,
    pub(super) below: Option<&'c PictureCells>,
}

/// Whether a command reads the texels around those that it draws.
pub(super) fn reads_around(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::BackgroundBlur { .. } | PaintCmd::Glass { .. } => true,
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => !bg_blurs.is_empty(),
        _ => false,
    }
}

impl CpuTinySkiaBackend<'_> {
    /// Fills an empty layer at `view` with the commands `range` of `dl` as Figma blurs them, in its own pictures.
    pub(in crate::raster::cpu) fn draw_blurred_layer<'d>(
        &mut self,
        dl: &'d DisplayList,
        range: Range<usize>,
        layer: &mut Pixmap,
        view: ReplayView,
        radius: f32,
        memo: &mut super::TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        let _op = crate::perf::op(crate::perf::PaintOp::Blur);
        let corner = view.frame.texel();
        let (width, height) = (layer.width(), layer.height());
        let (top, bottom) = self.surface_rows(view, height).unwrap_or((0, height));
        let lattice = Lattice::of(
            self.look.kernel,
            f64::from(radius) * f64::from(self.eff_scale),
        );
        let seen = [
            corner[0]..corner[0].saturating_add_unsigned(width),
            corner[1].saturating_add_unsigned(top)..corner[1].saturating_add_unsigned(bottom),
        ];
        let [across, down] = seen;
        let axes = [
            PictureAxis::new(lattice, 0, across),
            PictureAxis::new(lattice, 1, down),
        ];
        let extent = if dl.commands[range.clone()].iter().any(reads_around) {
            Extent::Whole
        } else {
            Extent::Read
        };
        let _cells_res = self.try_reserve_evicting(
            PictureCells::bytes(&axes, lattice) * self.passes.range().len(),
        )?;
        let mut blurred = Vec::with_capacity(self.passes.range().len());
        for pass in self.passes.range() {
            let cells = self.draw_pictures(
                &axes,
                (view, pass),
                extent,
                Kept::default(),
                &mut |backend, picture, view| {
                    backend.show_rows_of(dl, view, picture.height());
                    backend.replay_part(dl, range.clone(), picture, view, true, memo)
                },
            )?;
            blurred.push(cells.blurred(lattice, steps_of(&axes), false, self.rounding));
        }

        self.show_tables(
            &blurred.iter().collect::<Vec<_>>(),
            steps_of(&axes),
            [corner[0], corner[1].saturating_add_unsigned(top)],
            None,
            &mut layer.data_mut().as_chunks_mut::<4>().0[(top * width) as usize..],
        )
    }

    /// Stores what the canvas texels of `steps`, the first of them at `corner`, interpolate between the cells of each pass; `holes` is for colours whose alpha says what they weigh.
    pub(super) fn show_tables(
        &mut self,
        tables: &[&PictureCells],
        [columns, rows]: [&[CanvasStep]; 2],
        corner: [i32; 2],
        holes: Option<fn([f32; 4]) -> [f32; 4]>,
        pixels: &mut [[u8; 4]],
    ) -> DesignResult<()> {
        let noise = NoiseTile::of(self.look.dither)
            .map_err(|error| DesignError::Render(error.to_string()))?;
        let (passes, rounding) = (self.passes, self.rounding);
        let width = columns.len();
        let count = width * rows.len();
        let workers = (count * tables.len() / TEXELS_PER_WORKER).clamp(1, MAX_BLUR_WORKERS);
        let cells = tables.first().map_or(0, |cells| cells.width());
        let texel = size_of::<([f32; 4], f32, [u8; 4], [u16; 4])>();
        let row_bytes = cells * size_of::<[u16; 4]>() + width * texel;
        let _rows_res = self.try_reserve_evicting(workers * row_bytes)?;
        for_row_chunks(&mut pixels[..count], width, workers, |first, pixels| {
            let mut mixed = vec![[0; 4]; cells];
            let mut light = vec![[0.0; 4]; width];
            let mut offsets = vec![0.0; width];
            let mut stored = vec![[0; 4]; width];
            let mut sums = vec![[PASS_COUNT as u16 / 2; 4]; width];
            for (row, out) in (first..).zip(pixels.chunks_exact_mut(width)) {
                // The tile wraps at a power of two, so the casts keep the phase of negative texels.
                let y = corner[1].wrapping_add(row as i32).cast_unsigned();
                noise.read_row(corner[0].cast_unsigned(), y, &mut offsets);
                for (pass, cells) in passes.range().zip(tables) {
                    let at = (columns, &rows[row]);
                    let seen = cells.read_row(&mut light, &mut mixed, at, pass, rounding);
                    let light = &mut light[seen.clone()];
                    if let Some(weighed) = holes {
                        for color in &mut *light {
                            *color = weighed(*color);
                        }
                    }
                    let offsets = &offsets[seen.clone()];
                    if tables.len() == 1 {
                        out.fill([0; 4]);
                        store_dithered(&mut out[seen], light, offsets);
                        continue;
                    }
                    let stored = &mut stored[seen.clone()];
                    store_dithered(stored, light, offsets);
                    let sums = sums[seen].as_flattened_mut();
                    for (sum, byte) in sums.iter_mut().zip(stored.as_flattened()) {
                        *sum += u16::from(*byte);
                    }
                }
                if tables.len() > 1 {
                    for (out, sum) in out.iter_mut().zip(&mut sums) {
                        *out = sum.map(|sum| (sum / PASS_COUNT as u16) as u8);
                        *sum = [PASS_COUNT as u16 / 2; 4];
                    }
                }
            }
        });
        Ok(())
    }

    /// Calls `draw` with an empty surface for every picture of `axes` in `pass`, and returns the cells that these make.
    ///
    /// `view` is any surface of the canvas; `draw` gets the scene as it lies in the picture.
    pub(super) fn draw_pictures(
        &mut self,
        axes: &[PictureAxis; 2],
        at: (ReplayView, usize),
        extent: Extent,
        kept: Kept<'_>,
        draw: &mut dyn FnMut(&mut Self, &mut Pixmap, ReplayView) -> DesignResult<()>,
    ) -> DesignResult<PictureCells> {
        let mut cells = PictureCells::empty(axes);
        self.draw_pictures_into(&mut cells, axes, at, extent, kept, draw)?;
        Ok(cells)
    }

    /// Like [`Self::draw_pictures`], writing into existing `cells` without clearing untouched entries.
    pub(super) fn draw_pictures_into(
        &mut self,
        cells: &mut PictureCells,
        axes: &[PictureAxis; 2],
        (view, pass): (ReplayView, usize),
        extent: Extent,
        kept: Kept<'_>,
        draw: &mut dyn FnMut(&mut Self, &mut Pixmap, ReplayView) -> DesignResult<()>,
    ) -> DesignResult<()> {
        let outside = (self.eff_scale, self.passes, self.visible_rows.take());
        self.passes = Passes::One(pass);
        let mut draw_all = || -> DesignResult<()> {
            for down in &axes[1].parts {
                for across in &axes[0].parts {
                    let part = [across, down];
                    let [[scale, x], [_, y]] =
                        [0, 1].map(|axis: usize| axes[axis].placement(part[axis], pass));
                    let side = axes[0].side();
                    let splits = extent == Extent::Read;
                    for area in PictureAxis::areas(axes, part, pass, kept.wanted, splits) {
                        let (corner, size) = match extent {
                            Extent::Whole => ([0; 2], [side; 2]),
                            Extent::Read => {
                                let texels = PictureAxis::texels(axes, part, &area);
                                let size = texels.each_ref().map(|texels| texels.len() as u32);
                                (texels.map(|texels| texels.start), size)
                            }
                        };
                        let (mut picture, _res) = self.alloc_pixmap_evicting(size[0], size[1])?;
                        self.eff_scale = (f64::from(outside.0) * scale) as f32;
                        draw(self, &mut picture, view.placed([scale, x, y], corner))?;
                        let texels = picture.data().as_chunks::<4>().0;
                        let rounding = self.rounding;
                        cells.reduce(axes, (part, pass), area, kept.below, rounding, |x, y| {
                            let [x, y] = [x - corner[0], y - corner[1]].map(|at| at as usize);
                            texels[y * size[0] as usize + x]
                        });
                    }
                }
            }
            Ok(())
        };
        let drawn = draw_all();
        (self.eff_scale, self.passes, self.visible_rows) = outside;
        drawn
    }
}

impl ReplayView {
    /// The same scene in a picture, whose texel `corner` is the first one of the surface.
    pub(super) fn placed(&self, [scale, x, y]: [f64; 3], corner: [i32; 2]) -> Self {
        let ts = self.frame.viewport(self.viewport_ts);
        let scaled = |v: f32, shift: f64| (f64::from(v) * scale + shift) as f32;
        let viewport_ts = Transform {
            sx: scaled(ts.sx, 0.0),
            kx: scaled(ts.kx, 0.0),
            tx: scaled(ts.tx, x),
            ky: scaled(ts.ky, 0.0),
            sy: scaled(ts.sy, 0.0),
            ty: scaled(ts.ty, y),
        };
        Self {
            viewport_ts,
            roi_offset: (corner[0] as f32, corner[1] as f32),
            frame: CanvasFrame::of_whole(viewport_ts, corner),
            page_origin: None,
        }
    }
}
