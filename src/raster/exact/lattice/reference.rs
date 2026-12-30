//! The blur cell by cell, as it was before it went over whole rows; the row version has to give the same bytes.

use std::ops::Range;

use super::canvas::divided;
use super::picture::FAR;
use super::{CanvasAxis, FigmaRounding, Lattice, PASS_COUNT, PictureCells, SHARE_ONE, Tent};
use crate::raster::exact::sampler::sampled;
use crate::raster::exact::store::{STORE_LEVELS, store_level};

type Pixel = [u8; 4];

impl Tent {
    /// What the pixels of a line, which has nothing beside its ends, weigh together around `middle`, in units; if they are `weighed`, the alpha of each says what its colour weighs.
    fn sum(
        &self,
        middle: usize,
        pixel: impl Fn(usize) -> Option<Pixel>,
        weighed: bool,
        mode: FigmaRounding,
    ) -> [f32; 4] {
        let read = |near: Option<usize>, far: Option<usize>, share: u32| {
            let [near, far] = [near, far].map(|at| at.and_then(&pixel).unwrap_or([0; 4]));
            std::array::from_fn(|channel| {
                let is_weighed = weighed && channel < 3;
                let value = |pixel: Pixel| {
                    let alpha = if is_weighed { pixel[3] } else { 1 };
                    u32::from(pixel[channel]) * u32::from(alpha)
                };
                let sum = (value(near) * (SHARE_ONE - share) + value(far) * share) * SHARE_ONE;
                let parts = if is_weighed { (sum + 127) / 255 } else { sum };
                sampled(parts, mode)
            })
        };
        let centre: [f32; 4] = read(Some(middle), None, 0);
        // Single floats added in this order, as a shader does it.
        let mut sums = centre.map(|value| value * self.middle as f32);
        for (near, tap) in (1..).step_by(2).zip(&self.taps) {
            let sides = [
                [near, near + 1].map(|away| middle.checked_sub(away)),
                [near, near + 1].map(|away| Some(middle + away)),
            ];
            for [near, far] in sides {
                let values: [f32; 4] = read(near, far, tap.share);
                for (sum, value) in sums.iter_mut().zip(values) {
                    *sum += value * tap.weight as f32;
                }
            }
        }
        sums
    }
}

impl PictureCells {
    /// The same cells after the tent went over them along both axes; if they are `is_opaque` as far as they are anything, their alpha is what weighs.
    pub(super) fn blurred_by_cells(
        mut self,
        lattice: Lattice,
        is_opaque: bool,
        mode: FigmaRounding,
    ) -> Self {
        let tent = lattice.tent();
        let [columns, rows] = self.size();
        let mut across = vec![[0; 4]; self.cells().len()];
        let lines = self.cells().chunks_exact(columns.max(1));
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
                self.cells_mut()[y * columns + x] = *cell;
            }
        }
        self
    }

    /// The same for cells that the box of a glass cuts as a whole: `places` says how the columns and the rows lie to it, and the first ones beside it hold what is `beyond`, or nothing.
    pub(super) fn boxed_by_cells(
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
        let size = self.source.size();
        let mut out = PictureCells::from_raw(size, vec![[0; 4]; size[0] * size[1]]);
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
                out.cells_mut()[self.index(line, other)] = cell;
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
        y * self.source.width() + x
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
        let source = |other: usize| self.source.cells()[self.index(line, other)].map(u32::from);
        if across == 0 {
            return source(other).map(|byte| byte * SHARE_ONE);
        }
        let nearest = neighbour(other, across, self.others).map_or([0; 4], source);
        let share = across.unsigned_abs() - 1;
        between(self.held(line, other), nearest, share)
    }

    fn held(&self, line: usize, other: usize) -> Parts {
        self.beside.map_or([0; 4], |cells| {
            cells.cells()[self.index(line, other)].map(u32::from)
        })
    }
}

/// `BlurredCanvas::new` as it was.
pub(super) struct CanvasByCells;

impl CanvasByCells {
    /// Of some passes; the cells of the others say nothing. `texel` is the canvas at the texel of a column and a row that the axes read; if it `is_opaque`, its alpha is what weighs.
    pub(super) fn cells_of(
        lattice: Lattice,
        [across, down]: [&CanvasAxis; 2],
        is_opaque: bool,
        (passes, mode): (Range<usize>, FigmaRounding),
        texel: impl Fn(i32, i32) -> Pixel,
    ) -> Vec<[Pixel; PASS_COUNT]> {
        let tent = lattice.tent();
        let stride = across.samples.len();
        let mut cells = vec![[[0; 4]; PASS_COUNT]; stride * down.samples.len()];
        let mut half: Vec<Pixel> = Vec::with_capacity(cells.len());
        let mut hard: Vec<Pixel> = vec![[0; 4]; stride];
        for pass in passes {
            half.clear();
            for y in down.samples.iter().map(|texels| texels[pass]) {
                if y == [None; 2] {
                    half.resize(half.len() + stride, [0; 4]);
                    continue;
                }
                for (cell, x) in hard.iter_mut().zip(&across.samples) {
                    let read = |x: Option<i32>, y: Option<i32>| {
                        x.zip(y).map_or([0; 4], |(x, y)| texel(x, y))
                    };
                    let [left, right] = x[pass];
                    let mut color = read(left, y[0]);
                    if left != right || y[0] != y[1] {
                        let all = [
                            color,
                            read(right, y[0]),
                            read(left, y[1]),
                            read(right, y[1]),
                        ];
                        color = std::array::from_fn(|channel| {
                            let sum: u32 = all.iter().map(|px| u32::from(px[channel])).sum();
                            store_level(sum * STORE_LEVELS / (4 * 255))
                        });
                    }
                    *cell = color;
                }
                for (cell, weights) in across.weights.iter().enumerate() {
                    let sums = tent.sum(cell, |at| hard.get(at).copied(), false, mode);
                    let weight = if is_opaque {
                        sums[3]
                    } else {
                        weights[pass] as f32
                    };
                    let [r, g, b, mut a] = divided(&sums, weight);
                    if is_opaque {
                        // The other pass weighs the colour by the alpha that is kept.
                        a = divided(&[sums[3]; 4], 1.0)[3];
                    }
                    half.push([r, g, b, a]);
                }
            }
            for (y, weights) in down.weights.iter().enumerate() {
                if weights[pass] <= 0.0 {
                    continue;
                }
                for (x, out) in cells[y * stride..][..stride].iter_mut().enumerate() {
                    let cell = |at: usize| half.get(at * stride + x).copied();
                    let sums = tent.sum(y, cell, is_opaque, mode);
                    let weight = if is_opaque {
                        sums[3]
                    } else {
                        weights[pass] as f32
                    };
                    out[pass] = divided(&sums, weight);
                }
            }
        }
        cells
    }
}
