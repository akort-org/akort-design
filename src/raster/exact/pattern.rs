//! Where the samples of a pattern fill read the picture of its cell.
//!
//! Figma draws the source of a pattern once into a picture and reads that with a linear sampler, once per
//! sample of the canvas. The sampler does not go on into the next cell: from the middle of the last texel on
//! it keeps reading that texel. Measured on cells of 12 x 14 with and without a gap, at 1x and 2x.

use kurbo::Affine;

use super::paint_space::{NodeBox, PaintSpace};
use super::sampler::sampled;
use super::{FigmaRounding, SAMPLE_OFFSETS_SIXTEENTHS};

/// Steps of the weights of a linear sampler.
const WEIGHT_STEPS: f32 = 256.0;

/// Least texels along the shorter side of the source.
const LEAST_TEXELS: f64 = 16.0;

/// Texels per unit of the node in the picture of a cell, for a canvas with so many.
///
/// That of a 12 x 14 source has the scale of the canvas. A 3 x 3 source has more; the bound itself is only known to lie
/// above 12 and not above 24 texels.
pub fn picture_scale(canvas_scale: f64, shorter_side: f64) -> f64 {
    let mut scale = canvas_scale;
    while shorter_side * scale < LEAST_TEXELS {
        scale *= 2.0;
    }
    scale
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellSpace {
    /// From the canvas to cells: every whole number is the corner of one.
    pub space: PaintSpace,
    /// Texels that a cell is wide and high, while the picture has only whole ones.
    pub cell_texels: [f32; 2],
    pub size: [u32; 2],
}

impl CellSpace {
    /// For cells of `cell` units that repeat from `start` in the node; `None` if no sample finds its place in one.
    pub fn new(
        (node_to_canvas, node_size): (Affine, [f32; 2]),
        (start, cell): ([f64; 2], [f64; 2]),
        scale: f64,
        size: [u32; 2],
    ) -> Option<Self> {
        let [across, down] = [0, 1].map(|axis: usize| f64::from(node_size[axis]) / cell[axis]);
        let [x, y] = [0, 1].map(|axis: usize| -start[axis] / cell[axis]);
        let to_cells = Affine::new([across, 0.0, 0.0, down, x, y]);
        let space = NodeBox::snapped(node_to_canvas, node_size).paint_space(to_cells);
        space.is_finite().then_some(Self {
            space,
            cell_texels: cell.map(|side| (side * scale) as f32),
            size,
        })
    }

    /// The same space for texels that are counted from `origin`.
    pub fn seen_from(self, origin: [i32; 2]) -> Self {
        Self {
            space: self.space.seen_from(origin),
            ..self
        }
    }

    /// The premultiplied colour in units that a pass takes for a canvas texel; `texel` gives the bytes of one of the picture. `cell_paint` in paint_eval.wgsl is the same.
    pub fn color(
        &self,
        (canvas_texel, pass): ([i32; 2], usize),
        rounding: FigmaRounding,
        texel: impl Fn(u32, u32) -> [u8; 4],
    ) -> [f32; 4] {
        let offset = SAMPLE_OFFSETS_SIXTEENTHS[pass];
        let place = self.space.at([0, 1]
            .map(|axis: usize| canvas_texel[axis] as f32 + f32::from(offset[axis]) * (1.0 / 16.0)));
        let [across, down] = [0, 1].map(|axis: usize| {
            let last = self.size[axis] - 1;
            let within = place[axis] - place[axis].floor();
            let at = (within * self.cell_texels[axis]).min(last as f32);
            let steps = (at * WEIGHT_STEPS + 0.5).floor() as i32 - WEIGHT_STEPS as i32 / 2;
            let share = (steps & 255) as u32;
            let low = steps >> 8;
            let read = |at: i32| at.max(0).cast_unsigned().min(last);
            [(read(low), 256 - share), (read(low + 1), share)]
        });
        let mut parts = [0_u32; 4];
        for (y, down) in down {
            for (x, across) in across {
                for (sum, byte) in parts.iter_mut().zip(texel(x, y)) {
                    *sum += u32::from(byte) * (across * down);
                }
            }
        }
        parts.map(|parts| sampled(parts, rounding))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::exact::{over, store};

    /// Cells `pt-grid` and `pt-gap` of Figma's second export at 1x: a red 12 x 14 source with round corners of 4.
    fn found(gap: [f64; 2], [x, y]: [i32; 2]) -> [f32; 3] {
        let cell = [12.0 * gap[0], 14.0 * gap[1]];
        let scale = picture_scale(2.0, 12.0);
        let size = cell.map(|side| (side * scale).round() as u32);
        let node = (Affine::scale(2.0), [82.0, 96.0]);
        let space = CellSpace::new(node, ([0.0; 2], cell), scale, size).unwrap();
        let source = |x: u32, y: u32| {
            let into_corner = |at: u32, side: f64| {
                let at = (f64::from(at) + 0.5) / 2.0;
                (4.0 - at).max(at - (side - 4.0))
            };
            let (dx, dy) = (into_corner(x, 12.0), into_corner(y, 14.0));
            let is_out = dx > 4.0 || dy > 4.0 || dx.max(0.0).hypot(dy.max(0.0)) > 4.0;
            if is_out { [0; 4] } else { [255, 0, 0, 255] }
        };
        let mut sums = [0.0_f32; 3];
        for texel in 0..4 {
            for pass in 0..4 {
                let at = [2 * x + texel % 2, 2 * y + texel / 2];
                let color = space.color((at, pass), FigmaRounding::Export, source);
                let drawn = over(color.map(store), [232, 232, 232, 255]);
                for (sum, byte) in sums.iter_mut().zip(drawn) {
                    *sum += f32::from(byte) / 16.0;
                }
            }
        }
        sums
    }

    #[test]
    fn a_fill_reads_the_picture_of_a_cell_with_a_linear_sampler() {
        let gap = [6.0, 4.0];
        let cases = [
            ([1.0; 2], [10, 1], [253, 13, 13]),
            ([1.0; 2], [11, 1], [241, 146, 146]),
            ([1.0; 2], [12, 1], [238, 167, 167]),
            ([1.0; 2], [10, 2], [255, 0, 0]),
            ([1.0; 2], [11, 2], [251, 36, 36]),
            ([1.0; 2], [12, 2], [250, 58, 58]),
            (gap, [10, 4], [255, 0, 0]),
            (gap, [11, 4], [253, 15, 15]),
            (gap, [12, 4], [233, 218, 218]),
            (gap, [13, 4], [232, 232, 232]),
        ];
        for (gap, at, figma) in cases {
            let ours = found(gap, at);
            let is_near = |(ours, figma): (f32, i32)| (ours - figma as f32).abs() <= 1.0;
            assert!(
                ours.into_iter().zip(figma).all(is_near),
                "{at:?}: {ours:?} {figma:?}"
            );
        }
    }

    #[test]
    fn a_small_source_gets_more_texels_than_the_canvas() {
        assert_eq!(picture_scale(2.0, 12.0), 2.0);
        assert_eq!(picture_scale(4.0, 12.0), 4.0);
        assert_eq!(picture_scale(2.0, 3.0), 8.0);
    }
}
