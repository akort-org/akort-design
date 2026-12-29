//! The cells of the pictures into which something is drawn again, for one pass: reduced, blurred and read as picture.wgsl and glass.wgsl do.

use super::canvas::divided;
use super::picture::FAR;
use super::{
    CanvasStep, CellArea, FigmaRounding, Lattice, PASS_COUNT, PictureAxis, PicturePart, SHARE_ONE,
    Tent,
};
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
    /// Exact byte size of one pass's cell table for `axes`, or `None` on overflow.
    pub fn cell_bytes(axes: &[PictureAxis; 2]) -> Option<usize> {
        let [across, down] = axes.each_ref().map(|axis| axis.cells as usize);
        across.checked_mul(down)?.checked_mul(size_of::<Pixel>())
    }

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

    pub(super) fn width(&self) -> usize {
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
        let mut across = vec![[0; 4]; self.cells.len()];
        let lines = self.cells.chunks_exact(columns.max(1));
        for (row, out) in lines.zip(across.chunks_exact_mut(columns.max(1))) {
            blur_line(&tent, row, out, |cell| {
                let sums = tent.sum(cell, |at| row.get(at).copied(), false, mode);
                if !is_opaque {
                    return divided(&sums, 1.0);
                }
                let [r, g, b, _] = divided(&sums, sums[3]);
                // The other pass weighs the colour by the alpha that is kept.
                [r, g, b, divided(&[sums[3]; 4], 1.0)[3]]
            });
        }
        let (mut line, mut out) = (vec![[0; 4]; rows], vec![[0; 4]; rows]);
        for x in 0..columns {
            for (y, cell) in line.iter_mut().enumerate() {
                *cell = across[y * columns + x];
            }
            blur_line(&tent, &line, &mut out, |cell| {
                let sums = tent.sum(cell, |at| line.get(at).copied(), is_opaque, mode);
                divided(&sums, if is_opaque { sums[3] } else { 1.0 })
            });
            for (y, cell) in out.iter().enumerate() {
                self.cells[y * columns + x] = *cell;
            }
        }
        self
    }

    /// The same for cells that the box of a glass cuts as a whole: `places` says how the columns and the rows lie to it, and the first ones beside it hold what is `beyond`, or nothing.
    pub fn boxed(
        self,
        lattice: Lattice,
        beyond: Option<&Self>,
        places: &[Vec<[i32; PASS_COUNT]>; 2],
        pass: usize,
        mode: FigmaRounding,
    ) -> Self {
        let tent = lattice.tent();
        let [columns, rows] = places;
        let along_rows = BoxedPass {
            source: &self,
            beside: beyond,
            axis: 0,
            lines: columns,
            others: rows,
            pass,
        };
        let across = along_rows.blurred(&tent, mode);
        let along_columns = BoxedPass {
            source: &across,
            beside: Some(&across),
            axis: 1,
            lines: rows,
            others: columns,
            pass,
        };
        along_columns.blurred(&tent, mode)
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

/// Of each value of a line, how many equal ones end with it.
fn runs<T: PartialEq>(line: &[T]) -> Vec<usize> {
    let mut runs = Vec::with_capacity(line.len());
    for (at, value) in line.iter().enumerate() {
        let is_equal = at > 0 && line[at - 1] == *value;
        runs.push(if is_equal { runs[at - 1] + 1 } else { 1 });
    }
    runs
}

/// Whether all that the tent reads around a value of a line is equal to it.
fn is_flat(runs: &[usize], at: usize, reach: usize) -> bool {
    runs.get(at + reach).is_some_and(|run| *run > 2 * reach)
}

/// Writes what `blurred` gives for each cell of a line, once for all that lie in the same flat colour.
fn blur_line(tent: &Tent, line: &[Pixel], out: &mut [Pixel], blurred: impl Fn(usize) -> Pixel) {
    let (runs, reach) = (runs(line), 2 * tent.taps.len());
    let mut known: Option<(Pixel, Pixel)> = None;
    for (at, out) in out.iter_mut().enumerate() {
        if !is_flat(&runs, at, reach) {
            *out = blurred(at);
            continue;
        }
        *out = match known {
            Some((color, found)) if color == line[at] => found,
            _ => blurred(at),
        };
        known = Some((line[at], *out));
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
    fn blurred(&self, tent: &Tent, mode: FigmaRounding) -> PictureCells {
        let mut out = PictureCells {
            size: self.source.size,
            cells: vec![[0; 4]; self.source.cells.len()],
        };
        let reach = 2 * tent.taps.len();
        for (other, across) in self.others.iter().map(|place| place[self.pass]).enumerate() {
            if across == FAR {
                continue;
            }
            // `None` beside the box.
            let inner = self.lines.iter().enumerate().map(|(line, place)| {
                (place[self.pass] == 0).then(|| self.inner_read(line, (other, across)))
            });
            let inner: Vec<Option<Parts>> = inner.collect();
            let runs = runs(&inner);
            let mut known: Option<(Parts, Pixel)> = None;
            for (line, place) in self.lines.iter().map(|place| place[self.pass]).enumerate() {
                if place == FAR {
                    continue;
                }
                let flat = inner[line].filter(|_| is_flat(&runs, line, reach));
                let cell = match (flat, known) {
                    (Some(color), Some((same, found))) if same == color => found,
                    _ => self.cell(&inner, line, (other, across), tent, mode),
                };
                if let Some(color) = flat {
                    known = Some((color, cell));
                }
                out.cells[self.index(line, other)] = cell;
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
    fn cell(
        &self,
        inner: &[Option<Parts>],
        line: usize,
        other: (usize, i32),
        tent: &Tent,
        mode: FigmaRounding,
    ) -> Pixel {
        let mut weight = tent.middle as f32;
        let middle = self.edge_read(inner, line, other);
        let mut sums = middle.map(|parts| sampled(parts, mode) * weight);
        for (near, tap) in (1..).step_by(2).zip(&tent.taps) {
            for side in [-1, 1] {
                let mut held = 0;
                let mut parts = [0; 4];
                for (away, share) in [(near, SHARE_ONE - tap.share), (near + 1, tap.share)] {
                    let Some(line) = line.checked_add_signed(side * away) else {
                        continue;
                    };
                    let read = inner.get(line).copied().flatten();
                    let Some(read) = read.filter(|_| share > 0) else {
                        continue;
                    };
                    held += share;
                    for (parts, read) in parts.iter_mut().zip(read) {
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
    fn edge_read(
        &self,
        inner: &[Option<Parts>],
        line: usize,
        (other, across): (usize, i32),
    ) -> Parts {
        let place = self.lines[line][self.pass];
        // What lies beyond the table is empty, as in glass.wgsl.
        let nearest = neighbour(line, place, self.lines);
        let inner = nearest.map_or([0; 4], |nearest| {
            inner[nearest].unwrap_or_else(|| self.inner_read(nearest, (other, across)))
        });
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
                let blurred = cells.blurred(lattice, false, mode);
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
        let blurred = cells.boxed(lattice, Some(&around), &places, pass, mode);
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
                    let cells = cells.boxed(lattice, None, &places, pass, mode);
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
}
