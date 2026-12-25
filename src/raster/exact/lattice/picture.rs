//! The pictures into which something is drawn again to be blurred: one for each pair of tiles and each pass, all of them reduced into one table of cells.

use std::ops::Range;

use super::{
    CanvasStep, LEAN_ONE, Lattice, PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS, SHARE_ONE, TilePart,
};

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
    /// Its cells in the table.
    table: Range<i32>,
}

/// A cell that is neither in a box nor the first one beside it.
pub(super) const FAR: i32 = 1 << 16;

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
                table: (cells.start + offset) as i32..(cells.end + offset) as i32,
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

    /// The cells of the table that have their one sample between two edges on the canvas in `pass`.
    pub fn cells_between(&self, part: &PicturePart, pass: usize, edges: [f64; 2]) -> Range<i32> {
        let [start, end] = self
            .on_cells(part, pass, edges)
            .map(|edge| (edge - 0.5).ceil() as i32 + part.offset);
        start..end.max(start)
    }

    /// Edges on the canvas in cells of the lattice, on the grid of 1/256 cell on which vertices lie.
    fn on_cells(&self, part: &PicturePart, pass: usize, edges: [f64; 2]) -> [f64; 2] {
        let sixteenths = SAMPLE_OFFSETS_SIXTEENTHS[pass][self.axis];
        let [scale, shift] = self.lattice.placement(part.tile, sixteenths, 1);
        let parts = f64::from(SHARE_ONE);
        edges.map(|edge| ((edge * scale + shift) * parts).round_ties_even() / parts)
    }

    /// Where each cell of the table lies in each pass to a box with these edges on the canvas.
    ///
    /// 0 stands for a cell in the box. The first one beside it reads the picture at the edge, so partly the neighbour in the box: that lies after it if the number is positive and before it if it is negative, and the number is 1 more than the share of the cell itself out of [`SHARE_ONE`]. All others are [`FAR`].
    pub fn places(&self, edges: [f64; 2]) -> Vec<[i32; PASS_COUNT]> {
        let mut places = vec![[FAR; PASS_COUNT]; self.cells as usize];
        for part in &self.parts {
            for pass in 0..PASS_COUNT {
                let inside = self.cells_between(part, pass, edges);
                if inside.is_empty() {
                    continue;
                }
                let mut put = |cell: i32, place: i32| {
                    if part.table.contains(&cell) {
                        let passes: &mut [i32; PASS_COUNT] = &mut places[cell as usize];
                        passes[pass] = place;
                    }
                };
                let [low, high] = self
                    .on_cells(part, pass, edges)
                    .map(|edge| edge + f64::from(part.offset));
                let own = |away: f64| ((1.0 - away) * f64::from(SHARE_ONE)).round() as i32 + 1;
                let (before, after) = (inside.start - 1, inside.end);
                put(before, own(low - f64::from(before) - 0.5));
                put(after, -own(f64::from(after) + 0.5 - high));
                for cell in inside.start.max(part.table.start)..inside.end.min(part.table.end) {
                    put(cell, 0);
                }
            }
        }
        places
    }

    /// Whether one of the [`Self::places`] is that of a cell beside the box.
    pub fn has_edge(places: &[[i32; PASS_COUNT]]) -> bool {
        let mut places = places.iter().flatten();
        places.any(|place| !matches!(*place, 0 | FAR))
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

    #[test]
    fn a_box_keeps_the_cells_whose_sample_it_holds() {
        let lattice = Lattice::new(20.0);
        let halved = PictureAxis::new(lattice, 0, 0..512);
        let axis = PictureAxis::new(lattice.straight(), 0, 0..512);
        let [left, right] = [100.3, 187.0];
        for (pass, offset) in SAMPLE_OFFSETS_SIXTEENTHS.iter().enumerate() {
            let part = &axis.parts[0];
            let kept = axis.cells_between(part, pass, [left, right]);
            let [scale, shift] = axis.placement(part, pass);
            let shift = shift + 0.5 - f64::from(offset[0]) / 16.0;
            let sample = |cell: i32| (f64::from(cell - part.offset) + 0.5 - shift) / scale;
            let grid = 1.0 / 256.0 / scale;
            assert!(sample(kept.start) > left - grid && sample(kept.start - 1) < left + grid);
            assert!(sample(kept.end - 1) < right + grid && sample(kept.end) > right - grid);
            // It asks for whole cells, whatever the texels of the picture are.
            let same = halved.cells_between(&halved.parts[0], pass, [left, right]);
            assert_eq!(same, kept);
            assert!(axis.cells_between(part, pass, [right, left]).is_empty());
        }
    }

    #[test]
    fn the_first_cell_beside_a_box_reads_its_edge() {
        // Two canvas texels and a bit make a cell.
        let axis = PictureAxis::new(Lattice::of_glass(8.0, true, false), 0, 0..512);
        let edges = [101.0, 187.0];
        let places = axis.places(edges);
        let part = &axis.parts[0];
        for (pass, offset) in SAMPLE_OFFSETS_SIXTEENTHS.iter().enumerate() {
            let kept = axis.cells_between(part, pass, edges);
            let [scale, shift] = axis.placement(part, pass);
            let shift = shift + 0.5 - f64::from(offset[0]) / 16.0;
            let sample = |cell: i32| (f64::from(cell - part.offset) + 0.5 - shift) / scale;
            let place = |cell: i32| places[cell as usize][pass];
            let own = |away: f64| 256.0 * (1.0 - away * scale) + 1.0;
            let before = own(edges[0] - sample(kept.start - 1));
            assert!((f64::from(place(kept.start - 1)) - before).abs() <= 1.0);
            let after = own(sample(kept.end) - edges[1]);
            assert!((f64::from(-place(kept.end)) - after).abs() <= 1.0);
            assert!(kept.clone().all(|cell| place(cell) == 0));
            assert_eq!([kept.start - 2, kept.end + 1].map(place), [FAR; 2]);
        }
    }
}
