//! The cells of the pictures into which something is drawn again, for one pass: reduced, blurred and read as picture.wgsl and glass.wgsl do.

use std::ops::Range;
use std::slice::from_ref;

use super::canvas::divided;
use super::picture::FAR;
use super::row_tent::{
    AcrossSource, Blur, Product, RowTent, Weights, max_workers_for, most_ranges, products_of,
    read_cells, scratch_bytes_for,
};
use super::{
    CanvasStep, CellArea, FigmaRounding, Lattice, PASS_COUNT, PictureAxis, PicturePart, SHARE_ONE,
    Tent,
};
use crate::raster::exact::progressive_blur::MAX_BLUR_WORKERS;
use crate::raster::exact::progressive_blur::rows::{Light, mix_rows, read_pairs};
use crate::raster::exact::sampler::{half_float, linear_read, sampled};
use crate::raster::exact::store::{STORE_LEVELS, store_level};

type Pixel = [u8; 4];

/// Worker limit and alpha-product table choice for a lattice blur pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlurOptions {
    pub max_workers: usize,
    pub cache_products: bool,
}

impl BlurOptions {
    pub const SINGLE: Self = Self {
        max_workers: 1,
        cache_products: false,
    };

    pub const fn full(is_opaque: bool) -> Self {
        Self {
            max_workers: MAX_BLUR_WORKERS,
            cache_products: is_opaque,
        }
    }
}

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
    /// Exact byte size of one pass's cell table for `axes`, or `None` on overflow.
    pub fn cell_bytes(axes: &[PictureAxis; 2]) -> Option<usize> {
        let [across, down] = axes.each_ref().map(|axis| axis.cells as usize);
        across.checked_mul(down)?.checked_mul(size_of::<Pixel>())
    }

    /// Bytes that the cells of two axes take, with those that a blur by `lattice` works in.
    pub fn bytes(axes: &[PictureAxis; 2], lattice: Lattice) -> usize {
        let size = axes.each_ref().map(|axis| axis.cells as usize);
        let cells = size[0].saturating_mul(size[1]);
        let blur = Self::blur_bytes(size, lattice, false);
        cells
            .saturating_mul(size_of::<Pixel>())
            .saturating_add(blur)
    }

    /// Most workers a blur pass over `size` cells with `lattice` would use.
    pub fn max_blur_workers(size: [usize; 2], lattice: Lattice) -> usize {
        max_workers_for(size, lattice.reach())
    }

    /// Heap bytes at most that a blur of so many columns and rows works in, beside the cells themselves.
    pub fn blur_bytes(size: [usize; 2], lattice: Lattice, is_opaque: bool) -> usize {
        Self::blur_bytes_for(size, lattice, is_opaque, BlurOptions::full(is_opaque))
    }

    /// Like [`Self::blur_bytes`], bounded to `options.max_workers` and optional `Product` table caching.
    pub fn blur_bytes_for(
        size: [usize; 2],
        lattice: Lattice,
        is_opaque: bool,
        options: BlurOptions,
    ) -> usize {
        let [across, down] = size;
        let has_products = is_opaque && options.cache_products;
        let products = if has_products {
            size_of::<Product>()
        } else {
            0
        };
        let tables = across
            .saturating_mul(down)
            .saturating_mul(size_of::<Pixel>() + products);
        // Of each axis what its lines weigh and whether they are held.
        let line = size_of::<f32>() + size_of::<bool>();
        let lines = across.saturating_add(down).saturating_mul(line);
        // The wanted columns, the same with those beside them, and the wanted rows.
        let ranges = (2 * most_ranges(across)).saturating_add(most_ranges(down));
        tables
            .saturating_add(lines)
            .saturating_add(ranges.saturating_mul(size_of::<Range<usize>>()))
            .saturating_add(scratch_bytes_for(
                size,
                lattice.reach(),
                has_products,
                options.max_workers.max(1),
            ))
    }

    pub fn empty(axes: &[PictureAxis; 2]) -> Self {
        let size = axes.each_ref().map(|axis| axis.cells as usize);
        Self {
            size,
            cells: vec![[0; 4]; size[0] * size[1]],
        }
    }

    pub fn cells(&self) -> &[[u8; 4]] {
        &self.cells
    }

    pub fn cells_mut(&mut self) -> &mut [[u8; 4]] {
        &mut self.cells
    }

    pub fn into_cells(self) -> Vec<[u8; 4]> {
        self.cells
    }

    pub(super) fn size(&self) -> [usize; 2] {
        self.size
    }

    pub fn width(&self) -> usize {
        self.size[0]
    }

    pub(super) fn from_raw(size: [usize; 2], cells: Vec<Pixel>) -> Self {
        Self { size, cells }
    }

    /// Writes the cells of an area of one part over those `below`; `texel` is the picture of `pass` at a column and a row.
    pub fn reduce(
        &mut self,
        axes: &[PictureAxis; 2],
        (part, pass): ([&PicturePart; 2], usize),
        [columns, rows]: CellArea,
        below: Option<&Self>,
        mode: FigmaRounding,
        texel: impl Fn(i32, i32) -> Pixel,
    ) {
        let per_cell = axes[0].per_cell() as i32;
        let [across, down] = axes.each_ref().map(|axis| axis.halves(pass));
        // Most of a picture is flat, and four equal texels give what the four before them gave.
        let mut known = ([[0; 4]; 4], [0; 4]);
        for row in rows {
            let y = (row - part[1].offset) * per_cell;
            for column in columns.clone() {
                let x = (column - part[0].offset) * per_cell;
                let at = row as usize * self.size[0] + column as usize;
                if per_cell == 1 {
                    let top = texel(x, y);
                    self.cells[at] = match below {
                        Some(ground) => crate::raster::exact::over(top, ground.cells[at]),
                        None => top,
                    };
                    continue;
                }
                let four = [[0, 0], [1, 0], [0, 1], [1, 1]].map(|[dx, dy]| texel(x + dx, y + dy));
                if below.is_none() && four == known.0 {
                    self.cells[at] = known.1;
                    continue;
                }
                let shares = [
                    across[0] * down[0],
                    across[1] * down[0],
                    across[0] * down[1],
                    across[1] * down[1],
                ];
                let all = four.iter().zip(shares);
                let read = std::array::from_fn(|channel| {
                    let parts = all.clone().map(|(px, part)| u32::from(px[channel]) * part);
                    // The four weights make 2^18, and each is a multiple of 4.
                    linear_read(parts.sum::<u32>() / 4)
                });
                let ground = below.map_or([0; 4], |below| below.cells[at]);
                self.cells[at] = level_over(read, ground, mode).map(store_level);
                known = (four, self.cells[at]);
            }
        }
    }

    /// The same cells after the tent went over them along both axes, as far as `steps` read them; if they are `is_opaque` as far as they are anything, their alpha is what weighs.
    pub fn blurred(
        self,
        lattice: Lattice,
        steps: [&[CanvasStep]; 2],
        is_opaque: bool,
        mode: FigmaRounding,
    ) -> Self {
        self.blurred_with(
            lattice,
            steps,
            is_opaque,
            mode,
            BlurOptions::full(is_opaque),
        )
    }

    /// Like [`Self::blurred`], bounded by `options`.
    pub fn blurred_with(
        self,
        lattice: Lattice,
        steps: [&[CanvasStep]; 2],
        is_opaque: bool,
        mode: FigmaRounding,
        options: BlurOptions,
    ) -> Self {
        let tent = RowTent::new(&lattice.tent(), mode);
        let weights = [Weights::Same(1.0); 2];
        self.blurred_by(&tent, steps.map(read_cells), is_opaque, weights, options)
    }

    /// The same with what the cells along each axis weigh, unless they are `is_opaque`.
    pub(super) fn blurred_by(
        mut self,
        tent: &RowTent,
        [columns, rows]: [Vec<Range<usize>>; 2],
        is_opaque: bool,
        weights: [Weights<'_>; 2],
        options: BlurOptions,
    ) -> Self {
        let [width, height] = self.size;
        let [first, second] = if is_opaque {
            // The other pass weighs the colour by the alpha that is kept.
            [true, false].map(|is_kept| Weights::Alpha { is_kept })
        } else {
            weights
        };
        let all_rows = 0..height;
        let along = Blur {
            width,
            wanted: [&columns, from_ref(&all_rows)],
            held: None,
            weights: first,
        };
        let max_workers = options.max_workers.max(1);
        let mut half = vec![[0; 4]; self.cells.len()];
        tent.along(&self.cells, along, max_workers, &mut half);
        let products = (is_opaque && options.cache_products).then(|| products_of(&half));
        let source = match products.as_deref() {
            Some(products) => AcrossSource::Products(products),
            None if is_opaque => AcrossSource::WeighedOnTheFly,
            None => AcrossSource::Plain,
        };
        let across = Blur {
            wanted: [&columns, &rows],
            weights: second,
            ..along
        };
        tent.across(&half, source, across, max_workers, &mut self.cells);
        self
    }

    /// The same for cells that the box of a glass cuts as a whole: `places` says how the columns and the rows lie to it, and the first ones beside it hold what is `beyond`, or nothing.
    pub fn boxed(
        self,
        lattice: Lattice,
        beyond: Option<&Self>,
        places: &[Vec<[i32; PASS_COUNT]>; 2],
        steps: [&[CanvasStep]; 2],
        pass: usize,
        mode: FigmaRounding,
    ) -> Self {
        self.boxed_with(
            lattice,
            beyond,
            places,
            steps,
            pass,
            mode,
            BlurOptions::full(false),
        )
    }

    /// Like [`Self::boxed`], bounded by `options`.
    #[allow(clippy::too_many_arguments)]
    pub fn boxed_with(
        self,
        lattice: Lattice,
        beyond: Option<&Self>,
        places: &[Vec<[i32; PASS_COUNT]>; 2],
        steps: [&[CanvasStep]; 2],
        pass: usize,
        mode: FigmaRounding,
        options: BlurOptions,
    ) -> Self {
        let tent = lattice.tent();
        let row_tent = RowTent::new(&tent, mode);
        let max_workers = options.max_workers.max(1);
        let [columns, rows] = places;
        let shown = steps.map(read_cells);
        let along_rows = BoxedPass {
            source: &self,
            beside: beyond,
            axis: 0,
            lines: columns,
            others: rows,
            pass,
        };
        // The first cells beside the box read their neighbours in it.
        let beside = shown[0].iter().map(|cells| {
            let start = cells.start.saturating_sub(1);
            start..(cells.end + 1).min(columns.len())
        });
        let beside: Vec<Range<usize>> = beside.collect();
        let all_rows = 0..rows.len();
        let wanted = [beside.as_slice(), from_ref(&all_rows)];
        let across = along_rows.blurred(&tent, &row_tent, wanted, max_workers, mode);
        drop(self);
        let along_columns = BoxedPass {
            source: &across,
            beside: Some(&across),
            axis: 1,
            lines: rows,
            others: columns,
            pass,
        };
        along_columns.blurred(&tent, &row_tent, [&shown[0], &shown[1]], max_workers, mode)
    }

    /// Reads a row (or contiguous span) of canvas texels between the cells, premultiplied and in units, and returns which of them may show something; `out` holds nothing else. `mixed` is as wide as the table.
    pub fn read_row(
        &self,
        out: &mut [Light],
        mixed: &mut [[u16; 4]],
        (columns, row): (&[CanvasStep], &CanvasStep),
        pass: usize,
        mode: FigmaRounding,
    ) -> Range<usize> {
        let Some((first_col, last_col)) = columns.first().zip(columns.last()) else {
            return 0..0;
        };
        let c_start = first_col.low as usize;
        let c_end = last_col.low as usize + 2;
        let width = self.size[0];
        let (near, next) = self.cells[row.low as usize * width..][..2 * width].split_at(width);
        let span = &mut mixed[c_start..c_end];
        mix_rows(
            span,
            &near[c_start..c_end],
            &next[c_start..c_end],
            row.shares[pass],
        );
        let is_seen = |cell: &[u16; 4]| *cell != [0; 4];
        let Some(first) = span.iter().position(is_seen) else {
            return 0..0;
        };
        let last = span.iter().rposition(is_seen).unwrap_or(first);
        let (first, last) = (c_start + first, c_start + last);
        // Later texels read later cells.
        let start = columns.partition_point(|step| (step.low as usize) + 1 < first);
        let end = columns.partition_point(|step| step.low as usize <= last);
        let seen = start..end.max(start);
        read_pairs(
            &mut out[seen.clone()],
            mixed,
            columns[seen.clone()].iter(),
            pass,
            mode,
        );
        seen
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

/// A pixel in parts of a byte.
type Parts = [u32; 4];

/// The nearer cell for so many parts out of [`SHARE_ONE`], the other one for the rest.
fn between(near: Parts, other: Parts, share: u32) -> Parts {
    std::array::from_fn(|channel| near[channel] * share + other[channel] * (SHARE_ONE - share))
}

/// The cell in the box beside one at this place, if the table has it.
fn neighbour(at: usize, place: i32, lines: &[[i32; PASS_COUNT]]) -> Option<usize> {
    let nearest = at.checked_add_signed(place.signum() as isize);
    nearest.filter(|nearest| *nearest < lines.len())
}

/// What the tent weighs around a cell in the box, of which it finds the cells that are `held`; added as the colours are.
fn weight_within(tent: &Tent, held: &[bool], line: usize) -> f32 {
    let mut weight = tent.middle as f32;
    for (near, tap) in (1..).step_by(2).zip(&tent.taps) {
        for side in [-1, 1] {
            let looks = [(near, SHARE_ONE - tap.share), (near + 1, tap.share)];
            let found = looks.iter().filter(|(away, _)| {
                let line = line.checked_add_signed(side * away);
                line.is_some_and(|line| held.get(line) == Some(&true))
            });
            let found: u32 = found.map(|(_, share)| share).sum();
            if found > 0 {
                weight += tap.weight as f32 * (found as f32 / SHARE_ONE as f32);
            }
        }
    }
    weight
}

/// Of each line that the box of a glass cuts, whether it lies in the box and what the tent weighs there.
struct BoxLines {
    held: Vec<bool>,
    weights: Vec<f32>,
}

impl BoxLines {
    fn new(tent: &Tent, lines: &[[i32; PASS_COUNT]], pass: usize) -> Self {
        let held: Vec<bool> = lines.iter().map(|at| at[pass] == 0).collect();
        let weights = (0..held.len()).map(|line| weight_within(tent, &held, line));
        Self {
            weights: weights.collect(),
            held,
        }
    }
}

/// One pass of the tent over cells that the box of a glass cuts as a whole; `boxed` in glass.wgsl is the same.
struct BoxedPass<'c> {
    source: &'c PictureCells,
    /// What the cells beside the box hold: before the first pass what lies beyond it.
    beside: Option<&'c PictureCells>,
    /// Along which it blurs.
    axis: usize,
    /// Places along this axis and along the other one.
    lines: &'c [[i32; PASS_COUNT]],
    others: &'c [[i32; PASS_COUNT]],
    pass: usize,
}

impl BoxedPass<'_> {
    /// Blurs the wanted columns and rows: those in the box as whole rows, and the first ones beside it cell by cell.
    fn blurred(
        &self,
        tent: &Tent,
        rows: &RowTent,
        wanted: [&[Range<usize>]; 2],
        max_workers: usize,
        mode: FigmaRounding,
    ) -> PictureCells {
        let mut out = PictureCells {
            size: self.source.size,
            cells: vec![[0; 4]; self.source.cells.len()],
        };
        let BoxLines { held, weights } = BoxLines::new(tent, self.lines, self.pass);
        let blur = Blur {
            width: self.source.size[0],
            wanted,
            held: Some(&held),
            weights: Weights::Cells(&weights),
        };
        if self.axis == 0 {
            rows.along(&self.source.cells, blur, max_workers, &mut out.cells);
        } else {
            rows.across(
                &self.source.cells,
                AcrossSource::Plain,
                blur,
                max_workers,
                &mut out.cells,
            );
        }
        let [lines, others] = [wanted[self.axis], wanted[1 - self.axis]];
        for other in others.iter().cloned().flatten() {
            let across = self.others[other][self.pass];
            for line in lines.iter().cloned().flatten() {
                let place = self.lines[line][self.pass];
                if (across, place) == (0, 0) {
                    continue;
                }
                out.cells[self.index(line, other)] = if [across, place].contains(&FAR) {
                    [0; 4]
                } else {
                    self.cell(line, (other, across), tent, mode)
                };
            }
        }
        out
    }

    fn index(&self, line: usize, other: usize) -> usize {
        let [x, y] = if self.axis == 0 {
            [line, other]
        } else {
            [other, line]
        };
        y * self.source.size[0] + x
    }

    /// The tent around a cell; what it finds beside the box does not weigh.
    fn cell(&self, line: usize, other: (usize, i32), tent: &Tent, mode: FigmaRounding) -> Pixel {
        let mut weight = tent.middle as f32;
        let middle = self.edge_read(line, other);
        let mut sums = middle.map(|parts| sampled(parts, mode) * weight);
        for (near, tap) in (1..).step_by(2).zip(&tent.taps) {
            for side in [-1, 1] {
                let mut held = 0;
                let mut parts = [0; 4];
                for (away, share) in [(near, SHARE_ONE - tap.share), (near + 1, tap.share)] {
                    let line = line.checked_add_signed(side * away);
                    let line = line.filter(|line| {
                        let place = self.lines.get(*line);
                        share > 0 && place.is_some_and(|place| place[self.pass] == 0)
                    });
                    let Some(line) = line else {
                        continue;
                    };
                    held += share;
                    for (parts, read) in parts.iter_mut().zip(self.inner_read(line, other)) {
                        *parts += read * share;
                    }
                }
                if held > 0 {
                    let tap_weight = tap.weight as f32;
                    for (sum, parts) in sums.iter_mut().zip(parts) {
                        *sum += sampled(parts, mode) * tap_weight;
                    }
                    weight += tap_weight * (held as f32 / SHARE_ONE as f32);
                }
            }
        }
        divided(&sums, weight)
    }

    /// The look-up in the middle of the tent, in 65,536 parts of a byte. That of the first cell beside the box is moved to the edge, so that it mixes its neighbour in the box with what lies beyond.
    fn edge_read(&self, line: usize, (other, across): (usize, i32)) -> Parts {
        let place = self.lines[line][self.pass];
        // What lies beyond the table is empty, as in glass.wgsl.
        let nearest = neighbour(line, place, self.lines);
        let inner = nearest.map_or([0; 4], |nearest| self.inner_read(nearest, (other, across)));
        if place == 0 {
            return inner.map(|parts| parts * SHARE_ONE);
        }
        let own = self.held(line, other);
        let own = if self.axis == 0 || across == 0 {
            own.map(|byte| byte * SHARE_ONE)
        } else {
            let nearest = neighbour(other, across, self.others);
            let nearest = nearest.map_or([0; 4], |nearest| self.held(line, nearest));
            between(own, nearest, across.unsigned_abs() - 1)
        };
        between(own, inner, place.unsigned_abs() - 1)
    }

    /// A cell in the box along this axis, in 256 parts of a byte; along the other one it may be the first beside it.
    fn inner_read(&self, line: usize, (other, across): (usize, i32)) -> Parts {
        let source = |other: usize| self.source.cells[self.index(line, other)].map(u32::from);
        if across == 0 {
            return source(other).map(|byte| byte * SHARE_ONE);
        }
        let nearest = neighbour(other, across, self.others).map_or([0; 4], source);
        let share = across.unsigned_abs() - 1;
        between(self.held(line, other), nearest, share)
    }

    fn held(&self, line: usize, other: usize) -> Parts {
        self.beside.map_or([0; 4], |cells| {
            cells.cells[self.index(line, other)].map(u32::from)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::BlurKernel;
    use crate::raster::exact::lattice::Wanted;

    const MODES: [FigmaRounding; 2] = [FigmaRounding::Export, FigmaRounding::Plugin];

    fn whole(axes: &[PictureAxis; 2], part: [&PicturePart; 2]) -> CellArea {
        PictureAxis::areas(axes, part, 0, Wanted::All, false).remove(0)
    }

    /// All cells of a picture that `texel` says.
    fn drawn(
        lattice: Lattice,
        mode: FigmaRounding,
        texel: impl Fn(i32, i32) -> Pixel,
    ) -> ([PictureAxis; 2], PictureCells) {
        let axes = [0, 1].map(|axis| PictureAxis::new(lattice, axis, 420..600));
        let mut cells = PictureCells::empty(&axes);
        for down in &axes[1].parts {
            for across in &axes[0].parts {
                cells.reduce(
                    &axes,
                    ([across, down], 1),
                    whole(&axes, [across, down]),
                    None,
                    mode,
                    &texel,
                );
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
                let steps = axes.each_ref().map(|axis| axis.steps.as_slice());
                let blurred = cells.blurred(lattice, steps, false, mode);
                for at in [20, 91, 92, 150] {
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
            let lattice = Lattice::of_glass(BlurKernel::Tent, 16.0, true, false);
            let (axes, below) = drawn(lattice, mode, |_, _| [10, 200, 30, 255]);
            for (above, want) in [
                ([0; 4], [10, 200, 30, 255]),
                ([90, 80, 70, 255], [90, 80, 70, 255]),
            ] {
                let mut cells = PictureCells::empty(&axes);
                let part = [&axes[0].parts[0], &axes[1].parts[0]];
                cells.reduce(
                    &axes,
                    (part, 0),
                    whole(&axes, part),
                    Some(&below),
                    mode,
                    |_, _| above,
                );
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
        let kept = [5..9, 7..8];
        let mode = FigmaRounding::Plugin;
        cells.reduce(&axes, (part, 0), kept, None, mode, |_, _| [255; 4]);
        let written = (cells.cells.iter().enumerate()).filter(|(_, cell)| **cell != [0; 4]);
        let expected: Vec<usize> = (5..9).map(|x| 7 * cells.size[0] + x).collect();
        assert_eq!(written.map(|(at, _)| at).collect::<Vec<_>>(), expected);
    }

    /// The picture of a glass over 101..187 on both axes, whose box holds `inside`, blurred with what lies `beyond`.
    fn blurred_box(inside: Pixel, beyond: Pixel) -> ([PictureAxis; 2], PictureCells) {
        const EDGES: [f64; 2] = [101.0, 187.0];
        let (lattice, mode, pass) = (
            Lattice::of_glass(BlurKernel::Tent, 8.0, true, false),
            MODES[0],
            2,
        );
        let axes = [0, 1].map(|axis| PictureAxis::new(lattice, axis, 101..187));
        let part = [&axes[0].parts[0], &axes[1].parts[0]];
        let kept = [0, 1].map(|axis: usize| axes[axis].cells_between(part[axis], pass, EDGES));
        let mut cells = PictureCells::empty(&axes);
        cells.reduce(&axes, (part, pass), kept, None, mode, |_, _| inside);
        let mut around = PictureCells::empty(&axes);
        around.reduce(
            &axes,
            (part, pass),
            whole(&axes, part),
            None,
            mode,
            |_, _| beyond,
        );
        let places = axes.each_ref().map(|axis| axis.places(EDGES));
        let blurred = cells.boxed(
            lattice,
            Some(&around),
            &places,
            axes.each_ref().map(|axis| axis.steps.as_slice()),
            pass,
            mode,
        );
        (axes, blurred)
    }

    #[test]
    fn a_box_that_begins_in_the_last_row_has_its_first_cell_in_the_table() {
        let (mode, edges) = (MODES[0], [[10.0, 90.0], [99.75, 180.0]]);
        for radius in [0.1, 0.8, 1.0, 1.1, 5.0] {
            let lattice = Lattice::of_glass(BlurKernel::Tent, radius, true, false);
            for pass in 0..PASS_COUNT {
                let shown = |rows| {
                    let axes = [0..100, rows]
                        .into_iter()
                        .enumerate()
                        .map(|(axis, seen)| PictureAxis::new(lattice, axis, seen));
                    let axes: [PictureAxis; 2] = axes.collect::<Vec<_>>().try_into().unwrap();
                    let part = [&axes[0].parts[0], &axes[1].parts[0]];
                    let mut cells = PictureCells::empty(&axes);
                    for area in PictureAxis::areas(&axes, part, pass, Wanted::Within(edges), false)
                    {
                        cells.reduce(&axes, (part, pass), area, None, mode, |_, _| [200; 4]);
                    }
                    let places = [0, 1].map(|axis: usize| axes[axis].places(edges[axis]));
                    let cells = cells.boxed(
                        lattice,
                        None,
                        &places,
                        axes.each_ref().map(|axis| axis.steps.as_slice()),
                        pass,
                        mode,
                    );
                    cells.evaluate([&axes[0].steps[50], &axes[1].steps[0]], pass, mode)
                };
                assert_eq!(shown(99..100), shown(99..140), "{radius} in pass {pass}");
            }
        }
    }

    #[test]
    fn a_boxed_picture_shows_what_lies_beyond_in_its_outermost_texels_alone() {
        let (inside, beyond) = ([200, 40, 0, 255], [0, 40, 200, 255]);
        let at = |cells: &([PictureAxis; 2], PictureCells), x: usize| {
            let (axes, cells) = cells;
            let color = cells.evaluate([&axes[0].steps[x], &axes[1].steps[40]], 2, MODES[0]);
            color.map(|unit| (unit * 255.0).round() as u8)
        };
        let same = blurred_box(inside, inside);
        let other = blurred_box(inside, beyond);
        for x in 0..86 {
            assert_eq!(at(&same, x), inside, "{x}");
        }
        assert_ne!([0, 85].map(|x| at(&other, x)), [inside; 2]);
        for x in 2..84 {
            assert_eq!(at(&other, x), inside, "{x}");
        }
    }

    #[test]
    fn the_estimate_covers_all_that_a_blur_allocates() {
        use crate::raster::exact::lattice::row_tent::{AcrossBuffers, AlongBuffers, heap_bytes};
        // The last ones reach many more cells than the lattices of common radii.
        for radius in [0.1, 1.0, 4.0, 9.0, 36.0, 700.0, 16_384.0, 1e5] {
            for kernel in [BlurKernel::Tent, BlurKernel::Gaussian] {
                let lattice = Lattice::of(kernel, radius);
                let tent = lattice.tent();
                let rows = RowTent::new(&tent, MODES[0]);
                for seen in [[0..1, 0..1], [0..3, 0..9_000], [-900..2_100, 5..700]] {
                    let [across, down] = seen;
                    let axes = [
                        PictureAxis::new(lattice, 0, across),
                        PictureAxis::new(lattice, 1, down),
                    ];
                    let size = axes.each_ref().map(|axis| axis.cells as usize);
                    let table = size[0] * size[1];
                    let ranges = axes
                        .each_ref()
                        .map(|axis| heap_bytes(&read_cells(&axis.steps)));
                    let places = axes.each_ref().map(|axis| axis.places([0.0, 80.0]));
                    let lines = places.each_ref().map(|places| {
                        let lines = BoxLines::new(&tent, places, 0);
                        heap_bytes(&lines.held) + heap_bytes(&lines.weights)
                    });
                    let natural_workers = rows.workers(table).min(size[1]);
                    for is_opaque in [false, true] {
                        let modes: &[bool] = if is_opaque { &[true, false] } else { &[false] };
                        for &cache_products in modes {
                            let has_products = is_opaque && cache_products;
                            let along =
                                AlongBuffers::new(size[0], 2 * tent.taps.len()).heap_bytes();
                            let across = AcrossBuffers::new(size[0], has_products).heap_bytes();
                            let products = if has_products {
                                size_of::<Product>()
                            } else {
                                0
                            };
                            for max_workers in 1..=MAX_BLUR_WORKERS {
                                let workers = natural_workers.min(max_workers);
                                let used = table * (size_of::<Pixel>() + products)
                                    + 2 * ranges[0]
                                    + ranges[1]
                                    + lines[0].max(lines[1])
                                    + heap_bytes(&tent.taps)
                                    + rows.heap_bytes()
                                    + workers * along.max(across);
                                let opts = BlurOptions {
                                    max_workers,
                                    cache_products,
                                };
                                let bound =
                                    PictureCells::blur_bytes_for(size, lattice, is_opaque, opts);
                                assert!(
                                    used <= bound,
                                    "{used} > {bound}: {kernel:?} {radius} {size:?} w={max_workers} cache={cache_products}"
                                );
                                // What it may hold too much is small beside the tables or a few KiB.
                                assert!(
                                    bound <= used + used / 4 + (8 << 10),
                                    "{bound} for {used}, {size:?} w={max_workers} cache={cache_products}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
