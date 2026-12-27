//! The pictures into which something is drawn again to be blurred: one for each pair of tiles and each pass, all of them reduced into one table of cells.

use std::ops::Range;

use super::{
    CanvasStep, LEAN_ONE, Lattice, PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS, SHARE_ONE, TilePart,
};

/// Parts of a cell that its two texels along an axis weigh together.
pub const HALVES_ONE: u32 = LEAN_ONE;

/// Which cells of a picture are wanted; the edges are those of the box of a glass on the canvas along both axes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Wanted {
    #[default]
    All,
    /// Those that have their sample in the box.
    Within([[f64; 2]; 2]),
    /// The first ones beside the box that the canvas shows.
    Beside([[f64; 2]; 2]),
    /// The 1-cell ring immediately outside the box within the table (used when `h <= 1` and `shown` starts at `inside.start`).
    Border([[f64; 2]; 2]),
}

/// Columns and rows of the table.
pub type CellArea = [Range<i32>; 2];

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
    /// Those of them that the canvas shows; the others are only blurred.
    shown: Range<i32>,
}

impl PicturePart {
    pub fn tile(&self) -> i64 {
        self.tile
    }

    pub fn table(&self) -> Range<i32> {
        self.table.clone()
    }

    pub fn shown(&self) -> Range<i32> {
        self.shown.clone()
    }

    /// The cells of the table for which the picture has texels.
    fn drawn(&self, per_cell: i32) -> Range<i32> {
        self.texels.start / per_cell + self.offset..self.texels.end / per_cell + self.offset
    }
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
        // The first cell beside the box of a glass reads its neighbour, also under a tent that reads one cell alone.
        let reach = (lattice.tent().reach() as i64).max(1);
        Self::with_reach(lattice, axis, seen, reach)
    }

    pub fn with_reach(lattice: Lattice, axis: usize, seen: Range<i32>, reach: i64) -> Self {
        let reach = reach.max(1);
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
                shown: (part.read.start + offset) as i32..(part.read.end + offset) as i32,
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
    pub fn on_cells(&self, part: &PicturePart, pass: usize, edges: [f64; 2]) -> [f64; 2] {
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

    /// The areas to draw for the cells of a part that are wanted in `pass`, none of them empty; they may overlap and hold a few more cells. Each is a drawing of its own, and there is one at most unless it `splits`.
    pub fn areas(
        axes: &[Self; 2],
        part: [&PicturePart; 2],
        pass: usize,
        wanted: Wanted,
        splits: bool,
    ) -> Vec<CellArea> {
        let per_cell = axes[0].per_cell() as i32;
        let drawn = part.map(|part| part.drawn(per_cell));
        let is_full = |area: &CellArea| area.iter().all(|cells| !cells.is_empty());
        let within = |edges: [[f64; 2]; 2]| {
            [0, 1].map(|axis: usize| axes[axis].cells_between(part[axis], pass, edges[axis]))
        };
        let (edges, any_table) = match wanted {
            Wanted::All => return Some(drawn).filter(is_full).into_iter().collect(),
            Wanted::Within(edges) => {
                let area = common(&within(edges), &drawn);
                return Some(area).filter(is_full).into_iter().collect();
            }
            Wanted::Beside(edges) => (edges, false),
            Wanted::Border(edges) => (edges, true),
        };
        let inside = within(edges);
        if !is_full(&inside) {
            return Vec::new();
        }
        let around = inside.clone().map(|cells| cells.start - 1..cells.end + 1);
        let around = common(&around, &drawn);
        let strips = [0, 1].into_iter().flat_map(|axis: usize| {
            let beside = [inside[axis].start - 1, inside[axis].end];
            let range = if any_table {
                &part[axis].table
            } else {
                &part[axis].shown
            };
            let shown = beside.map(|cell| range.contains(&cell).then_some(cell));
            let around = &around;
            shown.into_iter().flatten().map(move |cell| {
                let mut strip = around.clone();
                strip[axis] = cell.max(strip[axis].start)..(cell + 1).min(strip[axis].end);
                strip
            })
        });
        let strips: Vec<CellArea> = strips.filter(is_full).collect();
        // Every strip draws all again, so few of them have to be a good deal smaller.
        let size = |area: &CellArea| area.iter().map(|cells| cells.len() as u64).product::<u64>();
        if splits && 2 * strips.iter().map(size).sum::<u64>() < size(&around) {
            strips
        } else {
            (!strips.is_empty()).then_some(around).into_iter().collect()
        }
    }

    /// The texels of a picture under the cells of an area.
    pub fn texels(axes: &[Self; 2], part: [&PicturePart; 2], area: &CellArea) -> [Range<i32>; 2] {
        [0, 1].map(|axis: usize| {
            let per_cell = axes[axis].per_cell() as i32;
            let (cells, offset) = (&area[axis], part[axis].offset);
            (cells.start - offset) * per_cell..(cells.end - offset) * per_cell
        })
    }

    /// Whether the canvas shows a cell beside the box with these edges.
    pub fn shows_beside(axes: &[Self; 2], edges: [[f64; 2]; 2]) -> bool {
        let [across, down] = axes;
        let mut parts = (down.parts.iter()).flat_map(|y| across.parts.iter().map(move |x| [x, y]));
        parts.any(|part| {
            let wanted = Wanted::Beside(edges);
            (0..PASS_COUNT).any(|pass| !Self::areas(axes, part, pass, wanted, false).is_empty())
        })
    }

    /// Weights of the texels of a cell in `pass`, out of [`HALVES_ONE`].
    pub fn halves(&self, pass: usize) -> [u32; 2] {
        self.lattice
            .halves(SAMPLE_OFFSETS_SIXTEENTHS[pass][self.axis])
    }
}

fn common(a: &CellArea, b: &CellArea) -> CellArea {
    [0, 1].map(|axis: usize| {
        let start = a[axis].start.max(b[axis].start);
        start..a[axis].end.min(b[axis].end).max(start)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::BlurKernel;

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
        let axis = PictureAxis::new(
            Lattice::of_glass(BlurKernel::Tent, 8.0, true, false),
            0,
            0..512,
        );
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

    #[test]
    fn only_the_shown_ring_of_a_box_is_drawn_beside_it() {
        // The last one ends in the box, so that only its left and upper edge show.
        for (radius, seen, edges) in [
            (4.0, [100..300, 140..260], [[100.0, 300.0], [140.0, 260.0]]),
            (16.0, [20..900, 500..620], [[20.3, 899.6], [500.0, 620.0]]),
            (40.0, [30..90, 40..100], [[30.0, 400.0], [40.0, 300.0]]),
        ] {
            let [across, down] = seen;
            let axes = [
                PictureAxis::new(Lattice::new(radius), 0, across),
                PictureAxis::new(Lattice::new(radius), 1, down),
            ];
            let places = [0, 1].map(|axis: usize| axes[axis].places(edges[axis]));
            for y in &axes[1].parts {
                for x in &axes[0].parts {
                    let part = [x, y];
                    for pass in 0..PASS_COUNT {
                        let areas = |wanted| PictureAxis::areas(&axes, part, pass, wanted, true);
                        let (ring, inner) = (Wanted::Beside(edges), Wanted::Within(edges));
                        let (ring, inner, all) = (areas(ring), areas(inner), areas(Wanted::All));
                        let holds = |areas: &[CellArea], cell: [i32; 2]| {
                            let mut areas = areas.iter();
                            areas.any(|area| (0..2).all(|axis| area[axis].contains(&cell[axis])))
                        };
                        for row in y.table.clone() {
                            for column in x.table.clone() {
                                let cell = [column, row];
                                let at = [0, 1].map(|axis: usize| {
                                    let passes: &[i32; PASS_COUNT] =
                                        &places[axis][cell[axis] as usize];
                                    passes[pass]
                                });
                                let is_in = at == [0, 0];
                                assert_eq!(holds(&inner, cell), is_in && holds(&all, cell));
                                let is_shown = |axis: usize| part[axis].shown.contains(&cell[axis]);
                                let is_beside = |axis: usize| !matches!(at[axis], 0 | FAR);
                                let is_read = !at.contains(&FAR)
                                    && (0..2).any(|axis| is_beside(axis) && is_shown(axis));
                                assert!(!is_read || !holds(&all, cell) || holds(&ring, cell));
                            }
                        }
                        let size = |areas: &[CellArea]| -> usize {
                            let size = |area: &CellArea| area[0].len() * area[1].len();
                            areas.iter().map(size).sum()
                        };
                        assert!(size(&inner) < size(&all));
                        assert!(size(&ring) <= size(&inner) + 2 * (x.table.len() + y.table.len()));
                    }
                }
            }
        }
    }
}
