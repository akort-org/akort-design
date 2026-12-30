//! The two directional passes of the progressive blur, row by row on several threads.

use std::ops::Range;
use std::sync::Mutex;

use super::super::FigmaRounding;
use super::plan::{BlurPlan, BoxLimits, ROW_PAD, Run, Span, quantize_shift, tap_coord};
use super::rows::{
    Light, Reaches, Texel, add_one, add_pair, divide_row, mix_rows, read_row, taps_of, weigh,
};
use super::{ProgressiveAxis, ProgressiveTable, div_exact};
use crate::engine::render_pool::run_ordered;
use crate::ir::BlurKernel;

/// Chunks of rows per thread, since rows of a small radius take less time.
const CHUNKS_PER_WORKER: usize = 4;
/// Cells of a row that are blurred together, so that their sums and looks stay in the nearest cache.
const BLOCK_CELLS: usize = 256;

/// Calls `job` with chunks of the rows of `out` on up to `workers` threads; each row is written by one thread, so their number changes nothing.
pub fn for_row_chunks<T: Send>(
    out: &mut [T],
    width: usize,
    workers: usize,
    job: impl Fn(usize, &mut [T]) + Sync,
) {
    if width == 0 || out.is_empty() {
        return;
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let workers = workers.min(cores).min(out.len().div_ceil(width)).max(1);
    if workers == 1 {
        job(0, out);
        return;
    }
    let rows = out
        .len()
        .div_ceil(width)
        .div_ceil(workers * CHUNKS_PER_WORKER);
    let chunks: Vec<Mutex<&mut [T]>> = out.chunks_mut(rows * width).map(Mutex::new).collect();
    run_ordered(
        &chunks,
        workers,
        |index, chunk| {
            let mut chunk = chunk.lock().unwrap_or_else(|held| held.into_inner());
            job(index * rows, &mut chunk);
        },
        |()| false,
    );
}

/// What one thread needs for a row of the table.
pub(super) struct RowBuffers {
    /// Two rows of bytes weighed together, with [`ROW_PAD`] cells on both sides that stay empty.
    mixed: Vec<[u16; 4]>,
    before: Vec<Light>,
    after: Vec<Light>,
    sums: Vec<Light>,
    /// Sum of the weights per cell.
    totals: Vec<f32>,
    weights: Vec<f32>,
    radii: Vec<f32>,
    inverses: Vec<f32>,
    taps: Vec<u8>,
    empty: Vec<Texel>,
}

impl RowBuffers {
    fn new(width: usize) -> Self {
        let padded = width + 2 * ROW_PAD;
        Self {
            mixed: vec![[0; 4]; padded],
            before: vec![[0.0; 4]; padded],
            after: vec![[0.0; 4]; width],
            sums: vec![[0.0; 4]; width],
            totals: vec![0.0; width],
            weights: vec![0.0; width],
            radii: vec![0.0; width],
            inverses: vec![0.0; width],
            taps: vec![0; width],
            empty: vec![[0; 4]; width],
        }
    }

    /// Exact heap bytes of the buffers for a table so wide, or `None` on overflow.
    pub(super) fn bytes(width: usize) -> Option<usize> {
        let padded = size_of::<[u16; 4]>() + size_of::<Light>();
        let plain = 2 * size_of::<Light>() + 4 * size_of::<f32>() + 1 + size_of::<Texel>();
        width
            .checked_add(2 * ROW_PAD)?
            .checked_mul(padded)?
            .checked_add(width.checked_mul(plain)?)
    }
}

/// The table that a stage reads, for one run of columns and one run of rows.
struct Tile<'t> {
    src: &'t [Texel],
    stride: usize,
    columns: &'t Range<usize>,
    rows: &'t Range<usize>,
    mode: FigmaRounding,
}

impl<'t> Tile<'t> {
    /// The cells of a row, counted from the first row of the tile, unless it lies outside.
    fn row(&self, row: i32) -> Option<&'t [Texel]> {
        let row = self.rows.start + usize::try_from(row).ok()?;
        self.rows
            .contains(&row)
            .then(|| &self.src[row * self.stride..][self.columns.clone()])
    }

    /// Weighs the rows around `(row, share)` together for `cells`, counted from the first column of the tile; `false` if nothing is there.
    fn mix(
        &self,
        mixed: &mut [[u16; 4]],
        empty: &[Texel],
        (row, share): (i32, u32),
        cells: Range<i32>,
    ) -> bool {
        let next = if share == 0 { None } else { self.row(row + 1) };
        let near = self.row(row);
        if near.is_none() && next.is_none() {
            return false;
        }
        let width = self.columns.len();
        let cells =
            cells.start.clamp(0, width as i32) as usize..cells.end.clamp(0, width as i32) as usize;
        if cells.is_empty() {
            return false;
        }
        let [near, next] = [near, next].map(|row| &row.unwrap_or(empty)[cells.clone()]);
        mix_rows(&mut mixed[ROW_PAD..][cells], near, next, share);
        true
    }

    /// Reads a mixed row at `cells` plus `shift`.
    fn read(
        &self,
        out: &mut [Light],
        mixed: &[[u16; 4]],
        first: usize,
        (shift, share): (i32, u32),
    ) {
        let from = (ROW_PAD + first) as i32 + shift;
        read_row(out, &mixed[from as usize..], share, self.mode);
    }
}

/// One stage of one pass, over all rows.
struct Stage<'s> {
    src: &'s [Texel],
    axis: &'s ProgressiveAxis,
    table: &'s ProgressiveTable,
    plan: &'s BlurPlan,
    limits: Option<&'s BoxLimits>,
    stage: usize,
    pass: usize,
    mode: FigmaRounding,
}

/// Blurs the kept cells along one direction, perpendicular to the gradient in stage 0 and along it in stage 1; other cells of `dst` are left alone. With the limits of a glass box the kernel ends at its edges.
#[allow(clippy::too_many_arguments)]
pub fn blur_stage_into(
    src: &[Texel],
    dst: &mut [Texel],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    plan: &BlurPlan,
    limits: Option<&BoxLimits>,
    (stage, pass): (usize, usize),
    mode: FigmaRounding,
) {
    let [width, height] = table.size;
    assert_eq!(src.len(), width * height);
    assert_eq!(dst.len(), width * height);
    let blur = Stage {
        src,
        axis,
        table,
        plan,
        limits,
        stage,
        pass,
        mode,
    };
    for_row_chunks(dst, width, plan.workers, |first, lines| {
        let mut buffers = RowBuffers::new(width);
        for (row, line) in (first..).zip(lines.chunks_exact_mut(width)) {
            blur.row(row, line, &mut buffers);
        }
    });
}

impl Stage<'_> {
    fn row(&self, row: usize, line: &mut [Texel], buffers: &mut RowBuffers) {
        let holds = |run: &&Run| run.kept[self.stage].contains(&row);
        let Some(rows) = self.plan.rows.iter().find(holds) else {
            return;
        };
        for (index, columns) in self.plan.columns.iter().enumerate() {
            let kept = columns.kept[self.stage].clone();
            if kept.is_empty() {
                continue;
            }
            let tile = Tile {
                src: self.src,
                stride: self.table.size[0],
                columns: &columns.cells,
                rows: &rows.cells,
                mode: self.mode,
            };
            buffers.mixed.fill([0; 4]);
            let start = columns.cells.start;
            for first in kept.clone().step_by(BLOCK_CELLS) {
                let block = first..(first + BLOCK_CELLS).min(kept.end);
                let cells = block.start - start..block.end - start;
                let most = self.reaches(row, start, &cells, buffers);
                let out = &mut line[block];
                match self.limits {
                    None => self.layer(&tile, index, row, cells, most, out, buffers),
                    Some(limits) => {
                        self.boxed(&tile, limits, index, row, cells, most, out, buffers);
                    }
                }
            }
        }
    }

    /// Fills in the radii of the cells and returns the most taps of any.
    fn reaches(
        &self,
        row: usize,
        start: usize,
        cells: &Range<usize>,
        buffers: &mut RowBuffers,
    ) -> usize {
        let down = self.table.row_u[row][self.pass];
        let is_gaussian = self.axis.kernel == BlurKernel::Gaussian;
        let mut most = 0;
        for cell in cells.clone() {
            let radius = self
                .axis
                .radius_of(self.table.col_u[start + cell][self.pass] + down);
            let taps = taps_of(radius);
            most = most.max(taps);
            buffers.radii[cell] = radius;
            buffers.taps[cell] = taps;
            // A cell that is not blurred has the weight 1 for itself.
            buffers.totals[cell] = if is_gaussian || taps == 0 {
                1.0
            } else {
                radius
            };
            buffers.inverses[cell] = if is_gaussian && taps > 0 {
                div_exact(1.0, radius)
            } else {
                0.0
            };
        }
        usize::from(most)
    }

    /// The part of `cells` between the first and the last one with a tap at `distance`, with the weights there.
    fn weights(
        &self,
        cells: &Range<usize>,
        distance: usize,
        (radii, inverses, taps): (&[f32], &[f32], &[u8]),
        weights: &mut [f32],
    ) -> Range<usize> {
        let reaches = |taps: &u8| usize::from(*taps) >= distance;
        let taps_here = &taps[cells.clone()];
        let first = taps_here.iter().position(reaches).unwrap_or(0);
        let last = taps_here.iter().rposition(reaches).map_or(0, |at| at + 1);
        let active = cells.start + first..cells.start + last.max(first);
        let reaches = Reaches {
            kernel: self.axis.kernel,
            radii: &radii[active.clone()],
            inverses: &inverses[active.clone()],
            taps: &taps[active.clone()],
        };
        weigh(&mut weights[active.clone()], &reaches, distance);
        active
    }

    /// The looks of a tap from `cells`, as spans of cells with one shift each.
    fn spans(&self, run: usize, distance: usize, side: usize) -> TapSpans<'_> {
        let [vx, _] = self.axis.pass_direction(self.stage);
        if self.axis.pass_direction(self.stage).contains(&0.0) {
            // Along an axis the taps lie on whole cells.
            let away = if vx == 0.0 { 0 } else { distance as i32 };
            TapSpans::Whole(if side == 0 { -away } else { away })
        } else {
            TapSpans::Slanted(self.plan.spans(self.stage, run, distance, side))
        }
    }

    /// Row and share that a tap reads from the row `at` of a tile.
    fn tap_row(&self, at: usize, distance: usize, side: usize) -> (i32, u32) {
        let [vx, vy] = self.axis.pass_direction(self.stage);
        if vy == 0.0 {
            (at as i32, 0)
        } else if vx == 0.0 {
            let away = distance as i32;
            (at as i32 + if side == 0 { -away } else { away }, 0)
        } else {
            quantize_shift(tap_coord(at, distance, side, vy))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layer(
        &self,
        tile: &Tile<'_>,
        run: usize,
        row: usize,
        cells: Range<usize>,
        most: usize,
        out: &mut [Texel],
        buffers: &mut RowBuffers,
    ) {
        let at = row - tile.rows.start;
        let own = &self.src[row * tile.stride..][tile.columns.clone()][cells.clone()];
        if most == 0 {
            out.copy_from_slice(own);
            return;
        }
        let RowBuffers {
            mixed,
            before,
            after,
            sums,
            totals,
            weights,
            radii,
            inverses,
            taps,
            empty,
        } = buffers;
        let empty = &empty[..tile.columns.len()];
        let reads = cells.start as i32 - most as i32..(cells.end + most) as i32;
        tile.mix(mixed, empty, (at as i32, 0), reads);
        tile.read(&mut sums[cells.clone()], mixed, cells.start, (0, 0));
        for cell in cells.clone() {
            sums[cell] = sums[cell].map(|light| light * totals[cell]);
        }
        let is_level = self.axis.pass_direction(self.stage)[1] == 0.0;
        if is_level {
            // One row holds all taps, so it is read once, with room for them on both sides.
            let from = ROW_PAD + cells.start - most;
            let line = &mut before[from..ROW_PAD + cells.end + most];
            read_row(line, &mixed[from..], 0, self.mode);
        }
        for distance in 1..=most {
            let active = self.weights(&cells, distance, (radii, inverses, taps), weights);
            let (sums, totals) = (&mut sums[active.clone()], &mut totals[active.clone()]);
            let weights = &weights[active.clone()];
            for (total, weight) in totals.iter_mut().zip(weights) {
                *total += 2.0 * weight;
            }
            if is_level {
                let at = |shift: usize| &before[shift..][..active.len()];
                let middle = ROW_PAD + active.start;
                add_pair(sums, at(middle - distance), at(middle + distance), weights);
                continue;
            }
            let looks = [&mut before[..], &mut after[..]];
            let mut side = 0;
            let found = looks.map(|look| {
                let spans = self.spans(run, distance, side);
                let place = self.tap_row(at, distance, side);
                side += 1;
                let look = &mut look[..active.len()];
                spans
                    .read(tile, (mixed, empty), place, &active, look)
                    .then_some(&*look)
            });
            match found {
                [Some(before), Some(after)] => add_pair(sums, before, after, weights),
                [Some(one), None] | [None, Some(one)] => add_one(sums, one, weights),
                [None, None] => {}
            }
        }
        divide_row(out, &sums[cells.clone()], &totals[cells.clone()]);
        for ((out, own), taps) in out.iter_mut().zip(own).zip(&taps[cells]) {
            if *taps == 0 {
                *out = *own;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn boxed(
        &self,
        tile: &Tile<'_>,
        limits: &BoxLimits,
        run: usize,
        row: usize,
        cells: Range<usize>,
        most: usize,
        out: &mut [Texel],
        buffers: &mut RowBuffers,
    ) {
        let RowBuffers {
            mixed,
            before,
            after,
            sums,
            totals,
            weights,
            radii,
            inverses,
            taps,
            empty,
        } = buffers;
        let empty = &empty[..tile.columns.len()];
        let at = row - tile.rows.start;
        // Of the box, in 256ths of a cell from the corner of the tile.
        let from_tile = |limit: i32, start: usize| limit - start as i32 * 256;
        let across = limits[0][tile.columns.start][self.pass];
        let across = across.map(|limit| from_tile(limit, tile.columns.start));
        let down = limits[1][row][self.pass].map(|limit| from_tile(limit, tile.rows.start));
        let middle = (at as i32 * 256).clamp(down[0], down[1]);
        let middle = (middle >> 8, (middle & 255) as u32);
        tile.read_clamped(
            mixed,
            empty,
            middle,
            across,
            &cells,
            &mut sums[cells.clone()],
        );
        for cell in cells.clone() {
            sums[cell] = sums[cell].map(|light| light * totals[cell]);
        }
        let [vx, vy] = self.axis.pass_direction(self.stage);
        let reads = cells.start as i32 - most as i32..(cells.end + most) as i32;
        if vy == 0.0 && most > 0 && tile.mix(mixed, empty, middle, reads) {
            let from = ROW_PAD + cells.start - most;
            let line = &mut before[from..ROW_PAD + cells.end + most];
            read_row(line, &mixed[from..], 0, self.mode);
        } else if vy == 0.0 {
            before.fill([0.0; 4]);
        }
        let in_units = |limits: [i32; 2]| limits.map(|limit| limit as f32 * 0.003_906_25);
        let (across_units, down_units) = (in_units(across), in_units(down));
        for distance in 1..=most {
            let active = self.weights(&cells, distance, (radii, inverses, taps), weights);
            for side in 0..2 {
                let away = distance as i32 * if side == 0 { -1 } else { 1 };
                // Taps outside of the box have no weight.
                let held = if vy == 0.0 {
                    let first = (across[0] + 255).div_euclid(256) - away;
                    let end = across[1].div_euclid(256) - away + 1;
                    first.max(0) as usize..end.max(0) as usize
                } else if vx == 0.0 {
                    let place = (at as i32 + away) * 256;
                    let is_in = place >= down[0] && place <= down[1];
                    if is_in { active.clone() } else { 0..0 }
                } else {
                    let y = tap_coord(at, distance, side, vy);
                    if y >= down_units[0] && y <= down_units[1] {
                        let x = |cell: usize| tap_coord(cell, distance, side, vx);
                        let before_box =
                            active.clone().take_while(|cell| x(*cell) < across_units[0]);
                        let first = active.start + before_box.count();
                        let in_box = (first..active.end).rev();
                        let after_box = in_box.take_while(|cell| x(*cell) > across_units[1]);
                        first..active.end - after_box.count()
                    } else {
                        0..0
                    }
                };
                let held = held.start.max(active.start)..held.end.min(active.end);
                if held.is_empty() {
                    continue;
                }
                let (sums, weights) = (&mut sums[held.clone()], &weights[held.clone()]);
                for (total, weight) in totals[held.clone()].iter_mut().zip(weights) {
                    *total += weight;
                }
                if vy == 0.0 {
                    let from = (ROW_PAD + held.start) as i32 + away;
                    add_one(sums, &before[from as usize..][..held.len()], weights);
                    continue;
                }
                let look = &mut after[..held.len()];
                let place = self.tap_row(at, distance, side);
                let found = if vx == 0.0 {
                    tile.read_clamped(mixed, empty, place, across, &held, look)
                } else {
                    let spans = self.spans(run, distance, side);
                    spans.read(tile, (mixed, empty), place, &held, look)
                };
                if found {
                    add_one(sums, look, weights);
                }
            }
        }
        divide_row(out, &sums[cells.clone()], &totals[cells]);
    }
}

impl Tile<'_> {
    /// Reads whole columns of a mixed row, but at the edges of a box for the cells beside it; `false`, with all of them empty, if nothing is there.
    fn read_clamped(
        &self,
        mixed: &mut [[u16; 4]],
        empty: &[Texel],
        place: (i32, u32),
        [low, high]: [i32; 2],
        cells: &Range<usize>,
        out: &mut [Light],
    ) -> bool {
        let split = |cell: i32| (cell.max(0) as usize).clamp(cells.start, cells.end);
        let first = split((low + 255).div_euclid(256));
        let last = split(high.div_euclid(256) + 1).max(first);
        let mut reads = first as i32..last as i32;
        for (is_beside, edge) in [(cells.start < first, low), (last < cells.end, high)] {
            if is_beside {
                let edge = edge >> 8;
                reads = reads.start.min(edge)..reads.end.max(edge + 2);
            }
        }
        if !self.mix(mixed, empty, place, reads) {
            out.fill([0.0; 4]);
            return false;
        }
        self.read(
            &mut out[first - cells.start..last - cells.start],
            mixed,
            first,
            (0, 0),
        );
        for (beside, edge) in [(cells.start..first, low), (last..cells.end, high)] {
            // Further out there is nothing, as beside the tile.
            let at = (edge >> 8) + ROW_PAD as i32;
            let mut read = [[0.0; 4]];
            if !beside.is_empty() && at >= 0 && (at as usize) + 1 < mixed.len() {
                read_row(
                    &mut read,
                    &mixed[at as usize..],
                    (edge & 255) as u32,
                    self.mode,
                );
            }
            out[beside.start - cells.start..beside.end - cells.start].fill(read[0]);
        }
        true
    }
}

/// The looks of one tap along a run of columns.
enum TapSpans<'s> {
    Whole(i32),
    Slanted(&'s [Span]),
}

impl TapSpans<'_> {
    /// Reads a row of the tile for `cells`; `false`, with `out` left alone, if nothing is there.
    fn read(
        &self,
        tile: &Tile<'_>,
        (mixed, empty): (&mut [[u16; 4]], &[Texel]),
        place: (i32, u32),
        cells: &Range<usize>,
        out: &mut [Light],
    ) -> bool {
        let spans = match self {
            Self::Whole(shift) => {
                let reads = cells.start as i32 + shift..cells.end as i32 + shift;
                if !tile.mix(mixed, empty, place, reads) {
                    return false;
                }
                tile.read(out, mixed, cells.start, (*shift, 0));
                return true;
            }
            Self::Slanted(spans) => *spans,
        };
        let from = spans.partition_point(|span| usize::from(span.start) <= cells.start) - 1;
        let to = spans.partition_point(|span| usize::from(span.start) < cells.end);
        let shifts = spans[from..to].iter().map(|span| i32::from(span.shift));
        let (least, most) = shifts.fold((i32::MAX, i32::MIN), |(least, most), shift| {
            (least.min(shift), most.max(shift))
        });
        let reads = cells.start as i32 + least..cells.end as i32 + most + 1;
        if !tile.mix(mixed, empty, place, reads) {
            return false;
        }
        for at in from..to {
            let span = spans[at];
            let start = usize::from(span.start).max(cells.start);
            let next = spans
                .get(at + 1)
                .map_or(cells.end, |next| usize::from(next.start));
            let look = &mut out[start - cells.start..next.min(cells.end) - cells.start];
            tile.read(
                look,
                mixed,
                start,
                (i32::from(span.shift), u32::from(span.share)),
            );
        }
        true
    }
}
