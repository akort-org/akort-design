//! The pictures into which something is drawn again to be blurred: one for each pair of tiles and each pass, all of them reduced into one table of cells.

use std::ops::Range;

use super::{CanvasStep, LEAN_ONE, Lattice, PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS, TilePart};

/// Parts of a cell that its two texels along an axis weigh together.
pub const HALVES_ONE: u32 = LEAN_ONE;

/// The texels that the pictures of one tile hold along an axis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PicturePart {
    tile: i64,
    /// Counted from the first cell of the lattice.
    pub texels: Range<i32>,
    /// What leads from a cell of the lattice to its place in the table.
    pub offset: i32,
}

/// Along one axis, for the canvas texels that show what is blurred.
#[derive(Debug, Clone, PartialEq)]
pub struct PictureAxis {
    lattice: Lattice,
    axis: usize,
    pub parts: Vec<PicturePart>,
    /// Of the table, for all parts.
    pub cells: u32,
    /// Where each texel reads the table.
    pub steps: Vec<CanvasStep>,
}

impl PictureAxis {
    pub fn new(lattice: Lattice, axis: usize, seen: Range<i32>) -> Self {
        let reach = lattice.tent().reach() as i64;
        let mut found = Self {
            lattice,
            axis,
            parts: Vec::new(),
            cells: 0,
            steps: Vec::new(),
        };
        for part in TilePart::all(seen, lattice) {
            let cells = part.read.start - reach..part.read.end + reach;
            let offset = i64::from(found.cells) - cells.start;
            found.cells += (cells.end - cells.start) as u32;
            // Beyond the picture there is nothing.
            let held = |cell: i64| (cell.clamp(0, lattice.cells) * lattice.per_cell) as i32;
            found.parts.push(PicturePart {
                tile: part.tile,
                texels: held(cells.start)..held(cells.end),
                offset: offset as i32,
            });
            found.steps.extend(part.seen.clone().map(|texel| {
                let (cell, share) = lattice.step(texel);
                CanvasStep {
                    low: (cell + offset) as u32,
                    shares: [share; PASS_COUNT],
                }
            }));
        }
        found
    }

    /// Texels of a whole picture along each of its sides.
    pub fn side(&self) -> u32 {
        (self.lattice.cells * self.lattice.per_cell) as u32
    }

    /// Texels that make a cell, 1 or 2.
    pub fn per_cell(&self) -> u32 {
        self.lattice.per_cell as u32
    }

    /// Scale and shift that take a canvas position to a picture whose texels are sampled where a canvas texel is in `pass`.
    pub fn placement(&self, part: &PicturePart, pass: usize) -> [f64; 2] {
        let sixteenths = SAMPLE_OFFSETS_SIXTEENTHS[pass][self.axis];
        let [scale, shift] = self
            .lattice
            .placement(part.tile, sixteenths, self.lattice.per_cell);
        // Figma samples the middle of a texel.
        [scale, shift + f64::from(sixteenths) / 16.0 - 0.5]
    }

    /// Weights of the texels of a cell in `pass`, out of [`HALVES_ONE`].
    pub fn halves(&self, pass: usize) -> [u32; 2] {
        self.lattice
            .halves(SAMPLE_OFFSETS_SIXTEENTHS[pass][self.axis])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_texel_reads_the_cells_whose_pictures_show_it() {
        for radius in [2.0, 4.0, 5.0, 32.0, 200.0] {
            let axis = PictureAxis::new(Lattice::new(radius), 1, 480..1100);
            assert_eq!((axis.parts.len(), axis.steps.len()), (3, 620));
            for (texel, step) in (480..).zip(&axis.steps) {
                let tile = i64::from(texel / 512);
                let part = axis.parts.iter().find(|part| part.tile == tile).unwrap();
                for (pass, offset) in SAMPLE_OFFSETS_SIXTEENTHS.iter().enumerate() {
                    let [scale, shift] = axis.placement(part, pass);
                    let sixteenths = f64::from(offset[1]) / 16.0;
                    // The sample of a canvas texel lies on that of the picture, wherever the pass puts them.
                    let at = (f64::from(texel) + sixteenths) * scale + shift - sixteenths + 0.5;
                    let cell = at / f64::from(axis.per_cell()) - 0.5;
                    let low = f64::from(step.low as i32 - part.offset);
                    assert!((-0.01..1.01).contains(&(cell - low)), "{radius} {texel}");
                }
            }
        }
    }

    #[test]
    fn the_tent_finds_all_its_cells_in_the_table() {
        let lattice = Lattice::new(32.0);
        let axis = PictureAxis::new(lattice, 0, 0..512);
        let reach = lattice.tent().reach() as u32;
        let lows = axis.steps.iter().map(|step| step.low);
        assert_eq!(lows.clone().min(), Some(reach));
        assert_eq!(lows.max(), Some(axis.cells - reach - 2));
    }
}
