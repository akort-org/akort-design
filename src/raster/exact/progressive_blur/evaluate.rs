//! What the texels of the canvas show of the blurred cells, blended with the sharp picture where the blur is small.

use std::ops::Range;

use super::super::FigmaRounding;
use super::super::lattice::{CanvasStep, PictureAxis, TILE_TEXELS};
use super::rows::{GATHERED, Light, Texel, add_sharp, mix_rows, read_pairs};
use super::{
    MAX_BLUR_WORKERS, ProgressiveAxis, ProgressiveSharpGrid, sharp_blend_weight,
    sharp_tile_clamp_offset,
};

/// The picture without blur, one texel for each of the canvas.
#[derive(Debug, Clone, Copy)]
pub struct SharpPicture<'p> {
    pub texels: &'p [Texel],
    pub size: [i32; 2],
    /// Canvas texel at its corner.
    pub origin: [i32; 2],
    /// Whether its edge goes on outside of it; otherwise nothing is there.
    pub goes_on: bool,
}

impl SharpPicture<'_> {
    /// Wide coordinates, as the neighbours of the outermost canvas texels are no `i32` any more.
    #[inline]
    pub(super) fn at(&self, x: i64, y: i64) -> Texel {
        let [width, height] = self.size.map(i64::from);
        let [left, top] = self.origin.map(i64::from);
        let (mut x, mut y) = (x - left, y - top);
        if self.goes_on {
            (x, y) = (x.clamp(0, width - 1), y.clamp(0, height - 1));
        } else if x < 0 || y < 0 || x >= width || y >= height {
            return [0; 4];
        }
        self.texels[y as usize * width as usize + x as usize]
    }
}

/// Blurred cells of one pass and all that the canvas texels `seen` read them with.
#[derive(Debug, Clone, Copy)]
pub struct SeenCells<'c> {
    pub cells: &'c [Texel],
    pub stride: usize,
    pub axis: &'c ProgressiveAxis,
    pub axes: &'c [PictureAxis; 2],
    pub grid: &'c ProgressiveSharpGrid,
    pub sharp: Option<SharpPicture<'c>>,
    pub seen: &'c [Range<i32>; 2],
    pub pass: usize,
    pub mode: FigmaRounding,
}

impl SeenCells<'_> {
    /// Exact heap bytes of the row buffers of all threads, or `None` on overflow; it does not hang on the cores of the machine.
    pub fn estimate_buffer_bytes(axes: &[PictureAxis; 2]) -> Option<usize> {
        let mixed = (axes[0].cells as usize).checked_add(axes[0].steps.len())?;
        let mixed = mixed.checked_add(2)?.checked_mul(size_of::<[u16; 4]>())?;
        let line = axes[0].steps.len().checked_mul(2 * size_of::<Light>())?;
        let workers = workers_for(axes[0].steps.len(), axes[1].steps.len());
        mixed.checked_add(line)?.checked_mul(workers)
    }

    /// Threads that are worth starting for the seen texels.
    pub fn workers(&self) -> usize {
        workers_for(self.seen[0].len(), self.seen[1].len())
    }

    /// What one thread needs for [`Self::read_row`].
    pub fn row_buffers(&self) -> TexelBuffers {
        TexelBuffers {
            mixed: vec![[0; 4]; self.stride],
            line: vec![[0.0; 4]; self.seen[0].len()],
            sharp: vec![[0; 4]; self.seen[0].len() + 2],
            look: vec![[0.0; 4]; self.seen[0].len()],
        }
    }

    /// A row of the seen texels, blurred and, in a sharp tile, blended with the sharp picture.
    pub fn read_row<'b>(&self, row: usize, buffers: &'b mut TexelBuffers) -> &'b [Light] {
        let y = self.seen[1].start + row as i32;
        self.mix_cells(&mut buffers.mixed, &self.axes[1].steps[row]);
        read_pairs(
            &mut buffers.line,
            &buffers.mixed,
            self.axes[0].steps.iter(),
            self.pass,
            self.mode,
        );
        if self.grid.any_sharp_in_pass(self.pass) {
            let columns = self.seen[0].clone();
            let mut start = columns.start;
            while start < columns.end {
                // All texels of a tile are sharp, or none.
                let tile = i64::from(start).div_euclid(TILE_TEXELS) + 1;
                let end = (tile * TILE_TEXELS).min(i64::from(columns.end)) as i32;
                if self.grid.is_tile_sharp(start, y, self.pass) {
                    self.read_sharp(row, start..end, buffers);
                }
                start = end;
            }
        }
        &buffers.line
    }

    /// Four looks for each texel of a sharp tile, a quarter of a texel around its middle: at the cells and, the more the smaller the radius is there, at the picture without blur.
    fn read_sharp(&self, row: usize, texels: Range<i32>, buffers: &mut TexelBuffers) {
        let TexelBuffers {
            mixed,
            line,
            sharp,
            look,
        } = buffers;
        let first = (texels.start - self.seen[0].start) as usize;
        let columns = first..first + texels.len();
        let line = &mut line[columns.clone()];
        let look = &mut look[columns.clone()];
        let steps = &self.grid.sub_steps[0][columns.clone()];
        let along = &self.grid.sub_u[0][columns];
        let y = self.seen[1].start + row as i32;
        line.fill([0.0; 4]);
        for down in 0..2 {
            let step = &self.grid.sub_steps[1][row][down];
            self.mix_cells(mixed, step);
            let next = y + sharp_tile_clamp_offset(y, down);
            for (out, x) in sharp
                .iter_mut()
                .zip(i64::from(texels.start) - 1..=i64::from(texels.end))
            {
                let [near, next] = [i64::from(y), i64::from(next)]
                    .map(|y| self.sharp.map_or([0; 4], |all| all.at(x, y)));
                *out = std::array::from_fn(|channel| {
                    3 * u16::from(near[channel]) + u16::from(next[channel])
                });
            }
            for across in 0..2 {
                let steps = steps.iter().map(|steps| &steps[across]);
                read_pairs(look, mixed, steps, self.pass, self.mode);
                let down = self.grid.sub_u[1][row][down];
                let blocks = line.chunks_mut(GATHERED).zip(look.chunks(GATHERED));
                for (first, (sums, blurred)) in (0..).step_by(GATHERED).zip(blocks) {
                    let mut near = [[0; 4]; GATHERED];
                    let mut next = [[0; 4]; GATHERED];
                    let mut weights = [0.0; GATHERED];
                    for at in 0..sums.len() {
                        let column = first + at;
                        let away = sharp_tile_clamp_offset(texels.start + column as i32, across);
                        near[at] = sharp[column + 1];
                        next[at] = sharp[(column as i32 + 1 + away) as usize];
                        let radius = self.axis.radius_of(along[column][across] + down);
                        weights[at] = sharp_blend_weight(radius);
                    }
                    add_sharp(sums, [&near, &next], blurred, &weights, self.mode);
                }
            }
        }
        for sum in line {
            *sum = sum.map(|light| light * 0.25);
        }
    }

    /// Weighs the two rows of cells that a step down the canvas lies between.
    fn mix_cells(&self, mixed: &mut [[u16; 4]], step: &CanvasStep) {
        let above = step.low as usize * self.stride;
        let rows = &self.cells[above..above + 2 * self.stride];
        let (near, next) = rows.split_at(self.stride);
        mix_rows(mixed, near, next, step.shares[self.pass]);
    }
}

/// Texels that are worth a thread of their own.
const TEXELS_PER_WORKER: usize = 1 << 13;

/// The same on every machine, which may have fewer cores.
fn workers_for(width: usize, height: usize) -> usize {
    (width.saturating_mul(height) / TEXELS_PER_WORKER).clamp(1, MAX_BLUR_WORKERS)
}

/// The buffers of one thread that reads rows of the canvas.
#[derive(Debug)]
pub struct TexelBuffers {
    mixed: Vec<[u16; 4]>,
    line: Vec<Light>,
    /// Two rows of the sharp picture weighed together, with a texel more on both sides.
    sharp: Vec<[u16; 4]>,
    look: Vec<Light>,
}
