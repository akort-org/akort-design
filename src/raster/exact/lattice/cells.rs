//! The cells of the pictures into which something is drawn again, for one pass: reduced, blurred and read as picture.wgsl and glass.wgsl do.

use std::ops::Range;

use super::canvas::divided;
use super::{CanvasStep, FigmaRounding, Lattice, PictureAxis, PicturePart, SHARE_ONE};
use crate::raster::exact::sampler::{half_float, linear_read, sampled};
use crate::raster::exact::store::{STORE_LEVELS, store_level};

type Pixel = [u8; 4];

/// The cells of one pass in the table of two axes.
#[derive(Debug, Clone)]
pub struct PictureCells {
    size: [usize; 2],
    cells: Vec<Pixel>,
}

/// The 4096ths of a colour that was read over a byte below it: Figma blends it before it is stored.
fn level_over(read: Pixel16, ground: Pixel, mode: FigmaRounding) -> [u32; 4] {
    let (read, one) = match mode {
        FigmaRounding::Export => (read.map(half_float), 65_536),
        FigmaRounding::Plugin => (read, 65_535),
    };
    std::array::from_fn(|channel| {
        let sum =
            u64::from(read[channel]) * 255 + u64::from(one - read[3]) * u64::from(ground[channel]);
        (sum * u64::from(STORE_LEVELS) / (255 * u64::from(one))) as u32
    })
}

/// A colour in 1/65535.
type Pixel16 = [u32; 4];

impl PictureCells {
    /// Bytes that the cells of two axes take, with those that a blur works in.
    pub fn bytes(axes: &[PictureAxis; 2]) -> usize {
        let [across, down] = axes.each_ref().map(|axis| axis.cells as usize);
        across
            .saturating_mul(down)
            .saturating_mul(2 * size_of::<Pixel>())
    }

    pub fn empty(axes: &[PictureAxis; 2]) -> Self {
        let size = axes.each_ref().map(|axis| axis.cells as usize);
        Self {
            size,
            cells: vec![[0; 4]; size[0] * size[1]],
        }
    }

    /// Writes the cells of one part; `texel` is the picture of `pass` at a column and a row, empty beyond its edges.
    ///
    /// Only `kept` cells of the table are written, if there are any, and all are laid over those `below`.
    pub fn reduce(
        &mut self,
        axes: &[PictureAxis; 2],
        (part, pass): ([&PicturePart; 2], usize),
        kept: Option<[Range<i32>; 2]>,
        below: Option<&Self>,
        mode: FigmaRounding,
        texel: impl Fn(i32, i32) -> Pixel,
    ) {
        let per_cell = axes[0].per_cell() as i32;
        let [columns, rows] = [0, 1].map(|axis: usize| {
            let (texels, offset) = (&part[axis].texels, part[axis].offset);
            let cells = texels.start / per_cell + offset..texels.end / per_cell + offset;
            match &kept {
                Some(kept) => cells.start.max(kept[axis].start)..cells.end.min(kept[axis].end),
                None => cells,
            }
        });
        let [across, down] = axes.each_ref().map(|axis| axis.halves(pass));
        for row in rows {
            let y = (row - part[1].offset) * per_cell;
            for column in columns.clone() {
                let x = (column - part[0].offset) * per_cell;
                let at = row as usize * self.size[0] + column as usize;
                if per_cell == 1 && below.is_none() {
                    self.cells[at] = texel(x, y);
                    continue;
                }
                let all = [
                    (texel(x, y), across[0] * down[0]),
                    (texel(x + 1, y), across[1] * down[0]),
                    (texel(x, y + 1), across[0] * down[1]),
                    (texel(x + 1, y + 1), across[1] * down[1]),
                ];
                let read = std::array::from_fn(|channel| {
                    let parts = all.iter().map(|(px, part)| u32::from(px[channel]) * part);
                    // The four weights make 2^18, and each is a multiple of 4.
                    linear_read(parts.sum::<u32>() / 4)
                });
                let ground = below.map_or([0; 4], |below| below.cells[at]);
                self.cells[at] = level_over(read, ground, mode).map(store_level);
            }
        }
    }

    /// The same cells after the tent went over them along both axes; if they are `is_opaque` as far as they are anything, their alpha is what weighs.
    pub fn blurred(mut self, lattice: Lattice, is_opaque: bool, mode: FigmaRounding) -> Self {
        let tent = lattice.tent();
        let [columns, rows] = self.size;
        let mut half = Vec::with_capacity(self.cells.len());
        for row in self.cells.chunks_exact(columns.max(1)) {
            if row.iter().all(|cell| *cell == [0; 4]) {
                half.resize(half.len() + columns, [0; 4]);
                continue;
            }
            for cell in 0..columns {
                let sums = tent.sum(cell, |at| row.get(at).copied(), false, mode);
                half.push(if is_opaque {
                    let [r, g, b, _] = divided(&sums, sums[3]);
                    // The other pass weighs the colour by the alpha that is kept.
                    [r, g, b, divided(&[sums[3]; 4], 1.0)[3]]
                } else {
                    divided(&sums, 1.0)
                });
            }
        }
        for y in 0..rows {
            for x in 0..columns {
                let cell = |at: usize| half.get(at * columns + x).copied();
                let sums = tent.sum(y, cell, is_opaque, mode);
                let weight = if is_opaque { sums[3] } else { 1.0 };
                self.cells[y * columns + x] = divided(&sums, weight);
            }
        }
        self
    }

    /// What a canvas texel interpolates between its cells, premultiplied and in units.
    pub fn evaluate(&self, [x, y]: [&CanvasStep; 2], pass: usize, mode: FigmaRounding) -> [f32; 4] {
        let at = y.low as usize * self.size[0] + x.low as usize;
        let (above, below) = (&self.cells[at..], &self.cells[at + self.size[0]..]);
        let (right, down) = (x.shares[pass], y.shares[pass]);
        std::array::from_fn(|channel| {
            let line = |cells: &[Pixel]| {
                let [left, next] = [0, 1].map(|cell: usize| u32::from(cells[cell][channel]));
                left * (SHARE_ONE - right) + next * right
            };
            sampled(line(above) * (SHARE_ONE - down) + line(below) * down, mode)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODES: [FigmaRounding; 2] = [FigmaRounding::Export, FigmaRounding::Plugin];

    /// All cells of a picture that `texel` says.
    fn drawn(
        lattice: Lattice,
        mode: FigmaRounding,
        texel: impl Fn(i32, i32) -> Pixel,
    ) -> ([PictureAxis; 2], PictureCells) {
        let axes = [0, 1].map(|axis| PictureAxis::new(lattice, axis, 0..700));
        let mut cells = PictureCells::empty(&axes);
        for down in &axes[1].parts {
            for across in &axes[0].parts {
                cells.reduce(&axes, ([across, down], 1), None, None, mode, &texel);
            }
        }
        (axes, cells)
    }

    #[test]
    fn a_flat_picture_stays_flat() {
        for mode in MODES {
            for color in [[255; 4], [200, 100, 7, 255], [40, 3, 0, 90]] {
                let lattice = Lattice::new(16.0);
                let (axes, cells) = drawn(lattice, mode, |_, _| color);
                let blurred = cells.blurred(lattice, false, mode);
                for at in [100, 511, 512, 640] {
                    let steps = axes.each_ref().map(|axis| &axis.steps[at]);
                    let found = blurred.evaluate(steps, 1, mode);
                    for (unit, byte) in found.iter().zip(color) {
                        assert_eq!((unit * 255.0).round() as u8, byte, "{mode:?} at {at}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_picture_covers_the_cells_below_as_far_as_it_is_opaque() {
        for mode in MODES {
            let lattice = Lattice::of_glass(16.0, true, false);
            let (axes, below) = drawn(lattice, mode, |_, _| [10, 200, 30, 255]);
            for (above, want) in [
                ([0; 4], [10, 200, 30, 255]),
                ([90, 80, 70, 255], [90, 80, 70, 255]),
            ] {
                let mut cells = PictureCells::empty(&axes);
                let part = [&axes[0].parts[0], &axes[1].parts[0]];
                cells.reduce(&axes, (part, 0), None, Some(&below), mode, |_, _| above);
                assert_eq!(cells.cells[cells.size[0] + 1], want, "{mode:?}");
            }
        }
    }

    #[test]
    fn only_the_kept_cells_are_written() {
        let lattice = Lattice::new(16.0);
        let axes = [0, 1].map(|axis| PictureAxis::new(lattice, axis, 0..512));
        let mut cells = PictureCells::empty(&axes);
        let part = [&axes[0].parts[0], &axes[1].parts[0]];
        let kept = Some([5..9, 7..8]);
        let mode = FigmaRounding::Plugin;
        cells.reduce(&axes, (part, 0), kept, None, mode, |_, _| [255; 4]);
        let written = (cells.cells.iter().enumerate()).filter(|(_, cell)| **cell != [0; 4]);
        let expected: Vec<usize> = (5..9).map(|x| 7 * cells.size[0] + x).collect();
        assert_eq!(written.map(|(at, _)| at).collect::<Vec<_>>(), expected);
    }
}
