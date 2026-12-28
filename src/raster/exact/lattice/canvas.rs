//! Where a background blur reads the canvas and how it is weighed, as tables along one axis; what the blur reads is a box, so that the two axes are independent.

use std::ops::Range;

use super::{
    FigmaRounding, Lattice, PASS_COUNT, PictureCells, SAMPLE_OFFSETS_SIXTEENTHS, SHARE_ONE, Tent,
    TilePart, TilePartSpan, TurnedAxes,
};
use crate::raster::exact::sampler::sampled;
use crate::raster::exact::store::{STORE_LEVELS, store, store_level};

/// Beyond this no canvas has a texel.
const FARTHEST: f64 = 1e9;
/// Vertices lie on this grid of a cell.
const VERTEX_PARTS: f64 = 256.0;
/// More than what single floats round away, so that whole levels stay whole on every backend.
pub const LEVEL_SLACK: f32 = 1.000_002;

/// The first of the two neighbouring cells that a texel reads, and of each pass the share of the second one out of [`SHARE_ONE`]; one without weight has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasStep {
    pub low: u32,
    pub shares: [u32; PASS_COUNT],
}

/// Along one axis, for the canvas texels that a glass shows.
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasAxis {
    /// The texels of `steps`.
    pub seen: Range<i32>,
    /// Of each cell and pass the canvas texels under its two samples, which are the same where it has one; `None` outside of what the glass sees.
    pub samples: Vec<[[Option<i32>; 2]; PASS_COUNT]>,
    /// What the tent finds of a box of ones, for the cells of `samples`; a cell with nothing has 0.
    pub weights: Vec<[f64; PASS_COUNT]>,
    /// Of each texel.
    pub steps: Vec<CanvasStep>,
    /// Canvas texels that the cells read.
    pub read: Range<i32>,
    /// Tile spans of `samples` for turned blur passes.
    pub parts: Vec<TilePartSpan>,
}

impl CanvasAxis {
    /// `seen` are the shown canvas texels, `glass` the edges of its box and `held` the texels that the canvas has.
    pub fn new(
        lattice: Lattice,
        axis: usize,
        seen: Range<i32>,
        glass: [f64; 2],
        held: Range<i32>,
    ) -> Self {
        let reach = lattice.tent().reach() as i64;
        Self::with_reach(lattice, axis, seen, glass, held, reach)
    }

    /// Like [`Self::new`], with explicit cell padding `reach` around each tile's read range.
    pub fn with_reach(
        lattice: Lattice,
        axis: usize,
        seen: Range<i32>,
        glass: [f64; 2],
        held: Range<i32>,
        reach: i64,
    ) -> Self {
        let tent = lattice.tent();
        let shares: Vec<f64> = tent.shares().collect();
        let reach = reach.max(1);
        let mut found = Self {
            seen: seen.clone(),
            samples: Vec::new(),
            weights: Vec::new(),
            steps: Vec::new(),
            read: held.end..held.start,
            parts: Vec::new(),
        };
        for part in TilePart::all(seen, lattice) {
            let first = found.samples.len();
            let cells = part.read.start - reach..part.read.end + reach;
            let count = (cells.end - cells.start) as i32;
            found.parts.push(TilePartSpan {
                tile: part.tile,
                offset: first as i32 - cells.start as i32,
                table: first as i32..first as i32 + count,
            });
            let passes: [Vec<[Option<i32>; 2]>; PASS_COUNT] = std::array::from_fn(|pass| {
                let sixteenths = SAMPLE_OFFSETS_SIXTEENTHS[pass][axis];
                let [scale, shift] = lattice.placement(part.tile, sixteenths, lattice.per_cell);
                let snapped = |edge: f64| ((edge * scale + shift) * VERTEX_PARTS).round_ties_even();
                let [low, high] = glass.map(snapped);
                let sample = |sample: i64| {
                    let middle = sample as f64 + 0.5;
                    let at = middle * VERTEX_PARTS;
                    let texel = ((middle - shift) / scale).floor();
                    let mut texel = texel.clamp(-FARTHEST, FARTHEST) as i32;
                    // What the canvas shows was drawn with vertices on the same grid.
                    if snapped(f64::from(texel) + 1.0) <= at {
                        texel += 1;
                    } else if at < snapped(f64::from(texel)) {
                        texel -= 1;
                    }
                    (low <= at && at < high && held.contains(&texel)).then_some(texel)
                };
                let per_cell = lattice.per_cell;
                let both = |cell: i64| [0, per_cell - 1].map(|at| sample(cell * per_cell + at));
                cells.clone().map(both).collect()
            });
            let weight = |pass: usize, cell: usize| {
                let seen = |at: Option<usize>| {
                    let samples = at.and_then(|at| passes[pass].get(at));
                    samples.map_or(0, |samples| samples.iter().flatten().count())
                };
                let pairs = shares.iter().enumerate().map(|(away, share)| {
                    let sides = [cell.checked_sub(away), (away > 0).then_some(cell + away)];
                    share * 0.5 * sides.into_iter().map(seen).sum::<usize>() as f64
                });
                pairs.sum::<f64>()
            };
            for cell in 0..passes[0].len() {
                let texels = passes.each_ref().map(|pass| pass[cell]);
                for texel in texels.iter().flatten().flatten() {
                    found.read.start = found.read.start.min(*texel);
                    found.read.end = found.read.end.max(*texel + 1);
                }
                found.samples.push(texels);
                found
                    .weights
                    .push(std::array::from_fn(|pass| weight(pass, cell)));
            }
            for texel in part.seen.clone() {
                let (cell, share) = lattice.step(texel);
                let low = first + (cell - cells.start) as usize;
                let shares = std::array::from_fn(|pass| {
                    let has = |cell: usize| found.weights[cell][pass] > 0.0;
                    match (has(low), has(low + 1)) {
                        (true, false) => 0,
                        (false, true) => SHARE_ONE,
                        _ => share,
                    }
                });
                found.steps.push(CanvasStep {
                    low: low as u32,
                    shares,
                });
            }
        }
        found
    }

    /// Samples one MSAA pass of canvas texels into a cell table matching `fs_sample` in `glass.wgsl`.
    pub fn sample_pass(
        [across, down]: [&Self; 2],
        pass: usize,
        texel: impl Fn(i32, i32) -> Pixel,
    ) -> PictureCells {
        let size = [across.samples.len(), down.samples.len()];
        let mut raw = vec![[0_u8; 4]; size[0] * size[1]];
        let read = |x: Option<i32>, y: Option<i32>| x.zip(y).map_or([0; 4], |(x, y)| texel(x, y));
        for (row, y_pair) in down.samples.iter().map(|t| t[pass]).enumerate() {
            if y_pair == [None; 2] {
                continue;
            }
            let out_row = &mut raw[row * size[0]..(row + 1) * size[0]];
            for (dst, x_pair) in out_row
                .iter_mut()
                .zip(across.samples.iter().map(|t| t[pass]))
            {
                let [left, right] = x_pair;
                let mut color = read(left, y_pair[0]);
                if left != right || y_pair[0] != y_pair[1] {
                    let all = [
                        color,
                        read(right, y_pair[0]),
                        read(left, y_pair[1]),
                        read(right, y_pair[1]),
                    ];
                    color = std::array::from_fn(|ch| {
                        let sum: u32 = all.iter().map(|px| u32::from(px[ch])).sum();
                        store_level(sum * STORE_LEVELS / (4 * 255))
                    });
                }
                *dst = color;
            }
        }
        PictureCells::from_raw(size, raw)
    }
}

type Pixel = [u8; 4];

/// The blurred and weighed canvas in the cells of two axes.
#[derive(Debug)]
pub struct BlurredCanvas {
    stride: usize,
    cells: Vec<[Pixel; PASS_COUNT]>,
    is_opaque: bool,
}

impl BlurredCanvas {
    /// Bytes retained by the output cell table alone, or `None` on overflow.
    pub fn retained_bytes(axes: [&CanvasAxis; 2]) -> Option<usize> {
        let [across, down] = axes.map(|axis| axis.samples.len());
        across
            .checked_mul(down)?
            .checked_mul(size_of::<[Pixel; PASS_COUNT]>())
    }

    /// Bytes that this takes at most, with those it works in.
    pub fn bytes(axes: [&CanvasAxis; 2]) -> usize {
        let [across, down] = axes.map(|axis| axis.samples.len());
        let cells = across * down;
        cells * size_of::<[Pixel; PASS_COUNT]>()
            + cells * size_of::<Pixel>()
            + across * size_of::<Pixel>()
    }

    /// Peak bytes for [`Self::from_turned`] (retained output, two live pass tables, and staging).
    pub fn turned_bytes(
        axes: [&CanvasAxis; 2],
        turned: &TurnedAxes,
        lattice: Lattice,
    ) -> Option<usize> {
        let [across, down] = axes.map(|axis| axis.samples.len());
        let cell_bytes = across.checked_mul(down)?.checked_mul(size_of::<Pixel>())?;
        let out_bytes = cell_bytes.checked_mul(PASS_COUNT)?;
        let work_bytes = cell_bytes.checked_mul(2)?;
        let size = [u32::try_from(across).ok()?, u32::try_from(down).ok()?];
        let staging = turned.staging_bytes(lattice, size)?;
        out_bytes.checked_add(work_bytes)?.checked_add(staging)
    }

    /// Samples the canvas and runs the separable turned blur passes matching GPU `sample_cells` + `blur_turned_spans`.
    pub fn from_turned(
        lattice: Lattice,
        [across, down]: [&CanvasAxis; 2],
        turned: &TurnedAxes,
        is_opaque: bool,
        (passes, mode): (Range<usize>, FigmaRounding),
        texel: impl Fn(i32, i32) -> Pixel,
    ) -> Self {
        let stride = across.samples.len();
        let mut cells = vec![[[0; 4]; PASS_COUNT]; stride * down.samples.len()];
        let spans = [across.parts.as_slice(), down.parts.as_slice()];
        for pass in passes {
            let sampled = CanvasAxis::sample_pass([across, down], pass, &texel);
            let blurred = sampled.blurred_turned_spans(lattice, spans, turned, pass, mode);
            for (dst, &src) in cells.iter_mut().zip(blurred.cells()) {
                dst[pass] = src;
            }
        }
        Self {
            stride,
            cells,
            is_opaque: is_opaque && turned.box_uv.is_none(),
        }
    }

    /// Of some passes; the cells of the others say nothing. `texel` is the canvas at the texel of a column and a row that the axes read; if it `is_opaque`, its alpha is what weighs.
    pub fn new(
        lattice: Lattice,
        [across, down]: [&CanvasAxis; 2],
        is_opaque: bool,
        (passes, mode): (Range<usize>, FigmaRounding),
        texel: impl Fn(i32, i32) -> Pixel,
    ) -> Self {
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
        Self {
            stride,
            cells,
            is_opaque,
        }
    }

    /// The cells that the texels of a row interpolate.
    pub fn row(&self, y: &CanvasStep) -> BlurredRow {
        let row = |at: usize| &self.cells[at * self.stride..][..self.stride];
        let low = y.low as usize;
        let joined = |(above, below): (&[Pixel; PASS_COUNT], &[Pixel; PASS_COUNT])| {
            std::array::from_fn(|pass| {
                let share = y.shares[pass];
                std::array::from_fn(|channel| {
                    let [above, below] = [above, below].map(|cell| u32::from(cell[pass][channel]));
                    above * (SHARE_ONE - share) + below * share
                })
            })
        };
        BlurredRow {
            cells: row(low).iter().zip(row(low + 1)).map(joined).collect(),
            is_opaque: self.is_opaque,
        }
    }
}

/// One row of texels, still to be interpolated across.
#[derive(Debug)]
pub struct BlurredRow {
    cells: Vec<[[u32; 4]; PASS_COUNT]>,
    is_opaque: bool,
}

impl BlurredRow {
    /// The premultiplied canvas at a column of the axes, in units.
    pub fn evaluate(&self, x: &CanvasStep, pass: usize, mode: FigmaRounding) -> [f32; 4] {
        let low = x.low as usize;
        let (left, right) = (&self.cells[low][pass], &self.cells[low + 1][pass]);
        let share = x.shares[pass];
        let color: [f32; 4] = std::array::from_fn(|channel| {
            let sum = left[channel] * (SHARE_ONE - share) + right[channel] * share;
            sampled(sum, mode)
        });
        if self.is_opaque && color[3] > 0.0 && color[3] < 1.0 {
            // Cells without weight are left out, and all others are opaque.
            return color.map(|channel| channel / color[3]);
        }
        color
    }
}

impl Tent {
    /// What the pixels of a line, which has nothing beside its ends, weigh together around `middle`, in units; if they are `weighed`, the alpha of each says what its colour weighs.
    pub(super) fn sum(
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

/// Each pass divides by what it weighs and then stores, so that a flat colour stays the same up to the edge of a glass.
pub(super) fn divided(sums: &[f32; 4], weight: f32) -> Pixel {
    if weight <= 0.0 {
        return [0; 4];
    }
    sums.map(|sum| store((sum * LEVEL_SLACK).min(weight) / weight))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::BlurKernel;

    const PLUGIN: FigmaRounding = FigmaRounding::Plugin;

    /// A glass of radius 16 over 100..300 of a canvas of 0..400, read whole.
    fn axis(is_straight: bool, is_in_round_clip: bool) -> (Lattice, CanvasAxis) {
        let lattice = Lattice::of_glass(BlurKernel::Tent, 16.0, is_straight, is_in_round_clip);
        let axis = CanvasAxis::new(lattice, 0, 100..300, [100.0, 300.0], 0..400);
        (lattice, axis)
    }

    /// The store between the two directions may move a cell at the edge by a level.
    fn is_near(units: [f32; 4], bytes: [u8; 4]) -> bool {
        let pairs = units.iter().zip(bytes);
        pairs.fold(true, |near, (unit, byte)| {
            near && ((unit * 255.0).round() - f32::from(byte)).abs() <= 1.0
        })
    }

    #[test]
    fn a_flat_canvas_stays_flat_up_to_the_edges_of_the_glass() {
        let color = [200, 100, 7, 255];
        for (is_straight, is_in_round_clip) in [(true, false), (true, true), (false, false)] {
            let (lattice, axis) = axis(is_straight, is_in_round_clip);
            assert!(axis.read.start >= 100 && axis.read.end <= 300);
            for is_opaque in [false, true] {
                let blurred = BlurredCanvas::new(
                    lattice,
                    [&axis, &axis],
                    is_opaque,
                    (0..PASS_COUNT, PLUGIN),
                    |_, _| color,
                );
                for at in [0, 1, 100, 199] {
                    for pass in 0..PASS_COUNT {
                        let found =
                            blurred
                                .row(&axis.steps[0])
                                .evaluate(&axis.steps[at], pass, PLUGIN);
                        assert!(
                            is_near(found, color),
                            "{is_straight} {at} {pass}: {found:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hidden_texels_weigh_nothing_where_the_alpha_of_the_canvas_says_so() {
        let (lattice, axis) = axis(true, true);
        let texel = |x: i32, _| if x < 200 { [0; 4] } else { [9, 90, 180, 255] };
        let blurred = BlurredCanvas::new(
            lattice,
            [&axis, &axis],
            true,
            (0..PASS_COUNT, PLUGIN),
            texel,
        );
        let color = blurred
            .row(&axis.steps[50])
            .evaluate(&axis.steps[100], 0, PLUGIN);
        assert!(is_near(color, [9, 90, 180, 255]), "{color:?}");
    }

    #[test]
    fn a_first_pass_keeps_what_its_cells_weigh_for_the_second() {
        let (lattice, axis) = axis(true, false);
        // Rows of the left half are dark, those of the right half are light and hidden for the most part.
        let texel = |x: i32, y: i32| match (x < 200, y % 64 < 16) {
            (_, true) => [0, 0, 0, 255],
            (true, false) => [200, 200, 200, 255],
            (false, false) => [0; 4],
        };
        let blurred = BlurredCanvas::new(
            lattice,
            [&axis, &axis],
            true,
            (0..PASS_COUNT, PLUGIN),
            texel,
        );
        let [left, right] = [40, 180].map(|x| {
            let rows = (60..140).map(|y| {
                blurred
                    .row(&axis.steps[y])
                    .evaluate(&axis.steps[x], 0, PLUGIN)[0]
            });
            rows.sum::<f32>() / 80.0
        });
        // Without the weights each row would count the same, and what little is left on the right with it.
        assert!(left > 0.5 && right < 0.1, "{left} {right}");
    }

    #[test]
    fn only_a_glass_drawn_straight_has_one_sample_for_a_cell() {
        let all = [(true, false), (true, true), (false, false)].map(|(a, b)| axis(a, b).1);
        let has_two = all.each_ref().map(|axis| {
            // Cells are a little wider than two texels.
            assert!(axis.samples.len() < 135);
            let mut samples = axis.samples.iter().flatten();
            samples.any(|[a, b]| a.is_some() && b.is_some() && a != b)
        });
        assert_eq!(has_two, [false, true, true]);
    }
}
