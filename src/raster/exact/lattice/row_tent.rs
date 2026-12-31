//! The tent over whole rows of cells, along them or across them, bit for bit what it gives cell by cell.

use std::ops::Range;

use super::canvas::divided;
use super::{CanvasStep, FigmaRounding, SHARE_ONE, Tap, Tent};
use crate::raster::exact::progressive_blur::MAX_BLUR_WORKERS;
use crate::raster::exact::progressive_blur::rows::{Export, Light, Plugin, Reader, divide_row};
use crate::raster::exact::row_chunks::for_row_chunks;

type Pixel = [u8; 4];
/// What a cell weighs under its alpha: each colour times it, and the alpha times 255.
pub(super) type Product = [u16; 4];

/// Cells that are blurred together, so that their sums and looks stay in the nearest cache.
const BLOCK_CELLS: usize = 256;
/// Flat cells between two others that are not worth a block of their own.
const SHORT_RUN: usize = 16;
/// Looks at a cell that are worth a thread of their own.
const LOOKS_PER_WORKER: usize = 1 << 18;

#[cfg(test)]
std::thread_local! {
    /// Looks at a cell on this thread, to hold the work of a blur to a bound without a clock.
    pub(super) static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Threads for every pass that starts here, however small its table is.
    static FORCED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Runs `job`, whose blurs all get so many threads as far as they have the rows and the machine the cores.
#[cfg(test)]
pub(super) fn on_workers<R>(workers: usize, job: impl FnOnce() -> R) -> R {
    let outside = FORCED.replace(Some(workers));
    let result = job();
    FORCED.set(outside);
    result
}

/// A channel of a cell, as a linear look-up between two of them reads it.
pub(super) trait Channel: Copy {
    /// `linear_read` of both, weighed by `kept` and `share` out of 256.
    fn look(near: Self, far: Self, kept: u16, share: u16) -> u16;
}

impl Channel for u8 {
    #[inline(always)]
    fn look(near: Self, far: Self, kept: u16, share: u16) -> u16 {
        mixed_look(u16::from(near) * kept + u16::from(far) * share)
    }
}

impl Channel for u16 {
    #[inline(always)]
    fn look(near: Self, far: Self, kept: u16, share: u16) -> u16 {
        let mixed = u32::from(near) * u32::from(kept) + u32::from(far) * u32::from(share);
        weighed_look(mixed)
    }
}

/// `linear_read(mixed * 256)`, for 256 parts of a byte.
#[inline(always)]
pub(super) fn mixed_look(mixed: u16) -> u16 {
    mixed + ((mixed + 128) >> 8)
}

/// `linear_read((mixed * 256 + 127) / 255)`, for 256 parts of a [`Product`].
#[inline(always)]
pub(super) fn weighed_look(mixed: u32) -> u16 {
    // `mixed * 256 / 255` is `mixed` and a 255th of it, which these shifts give exactly.
    let rest = mixed + 127;
    let parts = mixed + ((rest + 1 + ((rest + 1) >> 8) + (rest >> 16)) >> 8);
    ((parts * 257 + 0x8000) >> 16) as u16
}

/// What the sums of a cell are divided by.
#[derive(Clone, Copy)]
pub(super) enum Weights<'w> {
    /// One number for all.
    Same(f32),
    /// The sum of its own alphas, which itself is kept if the other pass is still to come.
    Alpha { is_kept: bool },
    /// One for each cell along the blurred axis.
    Cells(&'w [f32]),
}

/// How `across` reads alpha-weighted or plain cells.
#[derive(Clone, Copy)]
pub(super) enum AcrossSource<'p> {
    Plain,
    Products(&'p [Product]),
    WeighedOnTheFly,
}

/// Which cells of a table are blurred, and how.
#[derive(Clone, Copy)]
pub(super) struct Blur<'b> {
    pub(super) width: usize,
    /// The columns and the rows that are wanted, in order; all others are left empty.
    pub(super) wanted: [&'b [Range<usize>]; 2],
    /// Whether a cell along the blurred axis holds something; those that do not are neither read nor written. `None` for all.
    pub(super) held: Option<&'b [bool]>,
    pub(super) weights: Weights<'b>,
}

impl Blur<'_> {
    fn wants_row(&self, y: usize) -> bool {
        self.wanted[1].iter().any(|rows| rows.contains(&y))
    }
}

/// One linear look-up to each side.
struct Look {
    near: isize,
    share: u16,
    weight: f32,
}

/// A tent for rows.
pub(super) struct RowTent {
    middle: f32,
    looks: Vec<Look>,
    /// Cells to each side that it looks at.
    reach: usize,
    mode: FigmaRounding,
}

/// The cells that `steps` read, as ranges in order with a gap after each, so [`most_ranges`] at most.
pub(super) fn read_cells(steps: &[CanvasStep]) -> Vec<Range<usize>> {
    let runs = || steps.chunk_by(|a, b| a.low <= b.low && b.low <= a.low + 2);
    let mut found = Vec::with_capacity(runs().count());
    found.extend(runs().map(|run| run[0].low as usize..run[run.len() - 1].low as usize + 2));
    found
}

/// Ranges of two cells or more that so many cells hold with a gap between each two.
pub(super) fn most_ranges(cells: usize) -> usize {
    cells.saturating_add(1) / 3
}

/// Runs of [`SHORT_RUN`] cells or more in a row.
fn most_runs(width: usize) -> usize {
    width / SHORT_RUN + 1
}

/// The same number on every machine, which may have fewer cores.
fn workers_for(cells: usize, looks: usize) -> usize {
    (cells.saturating_mul(looks) / LOOKS_PER_WORKER).clamp(1, MAX_BLUR_WORKERS)
}

fn bytes_of<T>(count: usize) -> usize {
    count.saturating_mul(size_of::<T>())
}

/// Most workers a pass over `size` cells with `reach` would use.
pub(super) fn max_workers_for([width, height]: [usize; 2], reach: usize) -> usize {
    let taps = reach.div_ceil(2);
    workers_for(width.saturating_mul(height), 2 * taps + 1).min(height)
}

/// Heap bytes at most of a tent that reaches so far and of up to `max_workers` threads of one pass over a table.
pub(super) fn scratch_bytes_for(
    [width, height]: [usize; 2],
    reach: usize,
    has_products: bool,
    max_workers: usize,
) -> usize {
    let taps = reach.div_ceil(2);
    let workers = max_workers_for([width, height], reach).min(max_workers);
    let row = AlongBuffers::bytes(width, 2 * taps).max(AcrossBuffers::bytes(width, has_products));
    // A `Vec` that is collected has room for 4.
    let tent = bytes_of::<Tap>(taps.max(4)).saturating_add(bytes_of::<Look>(taps.max(4)));
    workers.saturating_mul(row).saturating_add(tent)
}

/// What one thread needs to blur along rows.
pub(super) struct AlongBuffers {
    /// A row with nothing beside its ends.
    line: Vec<Pixel>,
    flat: Vec<Range<usize>>,
}

impl AlongBuffers {
    pub(super) fn new(width: usize, reach: usize) -> Self {
        Self {
            line: vec![[0; 4]; width + 2 * reach],
            flat: Vec::with_capacity(most_runs(width)),
        }
    }

    fn bytes(width: usize, reach: usize) -> usize {
        let line = bytes_of::<Pixel>(width.saturating_add(2 * reach));
        line.saturating_add(bytes_of::<Range<usize>>(most_runs(width)))
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        heap_bytes(&self.line) + heap_bytes(&self.flat)
    }
}

/// What one thread needs to blur across rows.
pub(super) struct AcrossBuffers {
    /// Rows beside the table.
    nothing: Vec<Pixel>,
    no_product: Vec<Product>,
    /// Pairs of equal neighbours in each column.
    equal: Vec<u32>,
    flat: Vec<Range<usize>>,
}

impl AcrossBuffers {
    pub(super) fn new(width: usize, is_weighed: bool) -> Self {
        Self {
            nothing: vec![[0; 4]; width],
            no_product: vec![[0; 4]; if is_weighed { width } else { 0 }],
            equal: vec![0; width],
            flat: Vec::with_capacity(most_runs(width)),
        }
    }

    fn bytes(width: usize, is_weighed: bool) -> usize {
        let product = if is_weighed { size_of::<Product>() } else { 0 };
        let cell = size_of::<Pixel>() + product + size_of::<u32>();
        let cells = width.saturating_mul(cell);
        cells.saturating_add(bytes_of::<Range<usize>>(most_runs(width)))
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        let rows = heap_bytes(&self.nothing) + heap_bytes(&self.no_product);
        rows + heap_bytes(&self.equal) + heap_bytes(&self.flat)
    }
}

#[cfg(test)]
pub(super) fn heap_bytes<T>(of: &Vec<T>) -> usize {
    of.capacity() * size_of::<T>()
}

pub(super) fn products_of(cells: &[Pixel]) -> Vec<Product> {
    cells.iter().map(product).collect()
}

fn product(cell: &Pixel) -> Product {
    let [r, g, b, a] = cell.map(u16::from);
    [r * a, g * a, b * a, a * 255]
}

impl RowTent {
    pub(super) fn new(tent: &Tent, mode: FigmaRounding) -> Self {
        let looks = (1..).step_by(2).zip(&tent.taps).map(|(near, tap)| Look {
            near,
            share: tap.share as u16,
            weight: tap.weight as f32,
        });
        Self {
            middle: tent.middle as f32,
            looks: looks.collect(),
            reach: 2 * tent.taps.len(),
            mode,
        }
    }

    pub(super) fn workers(&self, cells: usize) -> usize {
        #[cfg(test)]
        if let Some(workers) = FORCED.get() {
            return workers;
        }
        workers_for(cells, 2 * self.looks.len() + 1)
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        heap_bytes(&self.looks)
    }

    /// Blurs along the rows of `cells`, using at most `max_workers` threads.
    pub(super) fn along(
        &self,
        cells: &[Pixel],
        blur: Blur<'_>,
        max_workers: usize,
        out: &mut [Pixel],
    ) {
        let (width, reach) = (blur.width, self.reach);
        let workers = self.workers(cells.len()).min(max_workers.max(1));
        for_row_chunks(out, width, workers, |first, out| {
            let AlongBuffers { mut line, mut flat } = AlongBuffers::new(width, reach);
            for (y, out) in (first..).zip(out.chunks_exact_mut(width)) {
                out.fill([0; 4]);
                if !blur.wants_row(y) {
                    continue;
                }
                line[reach..][..width].copy_from_slice(&cells[y * width..][..width]);
                clear_beside(&mut line[reach..], blur.held);
                flat_runs(&line, reach, &mut flat);
                for columns in blur.wanted[0] {
                    for run in &flat {
                        let run = common(run, columns);
                        self.fill_flat(run, |x| line[reach + x], blur.weights, false, out);
                    }
                    each_gap(columns, &flat, |cells| {
                        let look = |from: usize, away: isize| {
                            &line[(reach + from).wrapping_add_signed(away)..]
                        };
                        self.blur_cells(cells, look, blur.weights, out);
                    });
                }
                clear_beside(out, blur.held);
            }
        });
    }

    /// Blurs across the rows of `cells`, using at most `max_workers` threads; `source` chooses plain, precomputed products, or on-the-fly alpha weighting.
    pub(super) fn across(
        &self,
        cells: &[Pixel],
        source: AcrossSource<'_>,
        blur: Blur<'_>,
        max_workers: usize,
        out: &mut [Pixel],
    ) {
        let (width, reach) = (blur.width, self.reach as isize);
        if width == 0 {
            return;
        }
        let height = cells.len() / width;
        let is_held = |y: usize| y < height && blur.held.is_none_or(|held| held[y]);
        let wanted: usize = blur.wanted[1].iter().map(Range::len).sum();
        let workers = self
            .workers(wanted.saturating_mul(width))
            .min(max_workers.max(1));
        let is_weighed = !matches!(source, AcrossSource::Plain);
        let has_products = matches!(source, AcrossSource::Products(_));
        for_row_chunks(out, width, workers, |first, out| {
            let AcrossBuffers {
                nothing,
                no_product,
                mut equal,
                mut flat,
            } = AcrossBuffers::new(width, has_products);
            // What lies beside the table is empty.
            let place = |y: isize| usize::try_from(y).ok().filter(|y| is_held(*y));
            let row = |y: isize| place(y).map_or(&nothing[..], |y| &cells[y * width..][..width]);
            let mut counted = isize::MIN;
            for (y, out) in (first..).zip(out.chunks_exact_mut(width)) {
                out.fill([0; 4]);
                if !is_held(y) || !blur.wants_row(y) {
                    continue;
                }
                let weights = match blur.weights {
                    Weights::Cells(weights) => Weights::Same(weights[y]),
                    other => other,
                };
                let at = y as isize;
                for y in counted.max(at - reach)..at + reach {
                    count_equal(&mut equal, row(y), row(y + 1));
                }
                counted = at + reach;
                let own = row(at);
                for columns in blur.wanted[0] {
                    flat_columns(&equal, columns, 2 * self.reach, &mut flat);
                    for run in &flat {
                        self.fill_flat(run.clone(), |x| own[x], weights, is_weighed, out);
                    }
                    each_gap(columns, &flat, |cells| match source {
                        AcrossSource::Plain => {
                            let look = |from: usize, away: isize| &row(at + away)[from..];
                            self.blur_cells(cells, look, weights, out);
                        }
                        AcrossSource::Products(products) => {
                            let look = |from: usize, away: isize| {
                                let row = place(at + away)
                                    .map_or(&no_product[..], |y| &products[y * width..][..width]);
                                &row[from..]
                            };
                            self.blur_cells(cells, look, weights, out);
                        }
                        AcrossSource::WeighedOnTheFly => {
                            let look = |from: usize, away: isize| &row(at + away)[from..];
                            self.blur_cells_weighed(cells, look, weights, out);
                        }
                    });
                }
            }
        });
    }

    /// Blurs cells around which all that the tent reads is the same, each colour once.
    fn fill_flat(
        &self,
        run: Range<usize>,
        color_at: impl Fn(usize) -> Pixel,
        weights: Weights<'_>,
        is_weighed: bool,
        out: &mut [Pixel],
    ) {
        let mut known = None;
        for x in run {
            let color = color_at(x);
            if color == [0; 4] {
                continue;
            }
            let weights = match weights {
                Weights::Cells(weights) => Weights::Same(weights[x]),
                other => other,
            };
            let weight = match weights {
                Weights::Same(weight) => weight.to_bits(),
                _ => 0,
            };
            let found = match known {
                Some((same, found)) if same == (color, weight) => found,
                _ => {
                    let mut found = [[0; 4]];
                    let color = [color];
                    if is_weighed {
                        let product = [product(&color[0])];
                        self.blur_cells(0..1, |_, _| &product[..], weights, &mut found);
                    } else {
                        self.blur_cells(0..1, |_, _| &color[..], weights, &mut found);
                    }
                    found[0]
                }
            };
            known = Some(((color_at(x), weight), found));
            out[x] = found;
        }
    }

    /// Blurs neighbouring cells of a row; `look` gives the cells from one on, as they lie so far away along the blurred axis.
    fn blur_cells<'c, C: Channel + 'c>(
        &self,
        cells: Range<usize>,
        look: impl Fn(usize, isize) -> &'c [[C; 4]],
        weights: Weights<'_>,
        out: &mut [Pixel],
    ) {
        self.blur_blocks(cells, weights, out, |start, sums| {
            let look = |away: isize| look(start, away);
            match self.mode {
                FigmaRounding::Export => self.sum::<C, Export>(sums, look),
                FigmaRounding::Plugin => self.sum::<C, Plugin>(sums, look),
            }
        });
    }

    /// Like [`Self::blur_cells`], computing alpha-weighted products on the fly without a precomputed table.
    fn blur_cells_weighed<'c>(
        &self,
        cells: Range<usize>,
        look: impl Fn(usize, isize) -> &'c [Pixel],
        weights: Weights<'_>,
        out: &mut [Pixel],
    ) {
        self.blur_blocks(cells, weights, out, |start, sums| {
            let look = |away: isize| look(start, away);
            match self.mode {
                FigmaRounding::Export => self.sum_weighed::<Export>(sums, look),
                FigmaRounding::Plugin => self.sum_weighed::<Plugin>(sums, look),
            }
        });
    }

    fn blur_blocks(
        &self,
        cells: Range<usize>,
        weights: Weights<'_>,
        out: &mut [Pixel],
        mut sum_block: impl FnMut(usize, &mut [Light]),
    ) {
        let mut sums = [[0.0; 4]; BLOCK_CELLS];
        let mut divisors = [1.0; BLOCK_CELLS];
        for start in cells.clone().step_by(BLOCK_CELLS) {
            let end = (start + BLOCK_CELLS).min(cells.end);
            let out = &mut out[start..end];
            let sums = &mut sums[..out.len()];
            let divisors = &mut divisors[..out.len()];
            sum_block(start, sums);
            match weights {
                Weights::Same(weight) => divisors.fill(weight),
                Weights::Cells(weights) => divisors.copy_from_slice(&weights[start..end]),
                Weights::Alpha { .. } => {
                    for (divisor, sum) in divisors.iter_mut().zip(&*sums) {
                        *divisor = sum[3];
                    }
                }
            }
            divide_row(out, sums, divisors);
            if let Weights::Alpha { is_kept: true } = weights {
                for (out, sum) in out.iter_mut().zip(&*sums) {
                    out[3] = divided(&[sum[3]; 4], 1.0)[3];
                }
            }
        }
    }

    /// Single floats added in this order, as a shader does it.
    fn sum<'c, C: Channel + 'c, R: Reader>(
        &self,
        sums: &mut [Light],
        look: impl Fn(isize) -> &'c [[C; 4]],
    ) {
        #[cfg(test)]
        LOOKS.set(LOOKS.get() + sums.len() * (2 * self.looks.len() + 1));
        begin::<C, R>(sums, look(0), self.middle);
        for Look {
            near,
            share,
            weight,
        } in &self.looks
        {
            let sides = [-near, -near - 1, *near, near + 1].map(&look);
            add_looks::<C, R>(sums, sides, *share, *weight);
        }
    }

    /// Bit-identical to [`Self::sum`] on `Product`, computing each cell's product on the fly.
    fn sum_weighed<'c, R: Reader>(&self, sums: &mut [Light], look: impl Fn(isize) -> &'c [Pixel]) {
        #[cfg(test)]
        LOOKS.set(LOOKS.get() + sums.len() * (2 * self.looks.len() + 1));
        begin_weighed::<R>(sums, look(0), self.middle);
        for Look {
            near,
            share,
            weight,
        } in &self.looks
        {
            let sides = [-near, -near - 1, *near, near + 1].map(&look);
            add_looks_weighed::<R>(sums, sides, *share, *weight);
        }
    }
}

// These two are not inlined: only as arguments are their slices known not to overlap, which lets them run on four lanes.

#[inline(never)]
fn begin<C: Channel, R: Reader>(sums: &mut [Light], cells: &[[C; 4]], weight: f32) {
    let sums = sums.as_flattened_mut();
    for (sum, cell) in sums.iter_mut().zip(cells.as_flattened()) {
        let read = C::look(*cell, *cell, SHARE_ONE as u16, 0);
        *sum = R::unit(u32::from(read)) * weight;
    }
}

/// Adds the look-ups before and after each cell, between the nearer and the farther one of two cells each.
#[inline(never)]
fn add_looks<C: Channel, R: Reader>(
    sums: &mut [Light],
    sides: [&[[C; 4]]; 4],
    share: u16,
    weight: f32,
) {
    let sums = sums.as_flattened_mut();
    let count = sums.len();
    let [before, far_before, after, far_after] = sides.map(|cells| &cells.as_flattened()[..count]);
    let kept = SHARE_ONE as u16 - share;
    for at in 0..count {
        let before = C::look(before[at], far_before[at], kept, share);
        let after = C::look(after[at], far_after[at], kept, share);
        let sum = sums[at] + R::unit(u32::from(before)) * weight;
        sums[at] = sum + R::unit(u32::from(after)) * weight;
    }
}

#[inline(never)]
fn begin_weighed<R: Reader>(sums: &mut [Light], cells: &[Pixel], weight: f32) {
    for (sum, cell) in sums.iter_mut().zip(cells) {
        for (sum, ch) in sum.iter_mut().zip(product(cell)) {
            let read = u16::look(ch, ch, SHARE_ONE as u16, 0);
            *sum = R::unit(u32::from(read)) * weight;
        }
    }
}

#[inline(never)]
fn add_looks_weighed<R: Reader>(sums: &mut [Light], sides: [&[Pixel]; 4], share: u16, weight: f32) {
    let count = sums.len();
    let [before, far_before, after, far_after] = sides.map(|cells| &cells[..count]);
    let kept = SHARE_ONE as u16 - share;
    for at in 0..count {
        let pb = product(&before[at]);
        let pfb = product(&far_before[at]);
        let pa = product(&after[at]);
        let pfa = product(&far_after[at]);
        for ch in 0..4 {
            let before = u16::look(pb[ch], pfb[ch], kept, share);
            let after = u16::look(pa[ch], pfa[ch], kept, share);
            let sum = sums[at][ch] + R::unit(u32::from(before)) * weight;
            sums[at][ch] = sum + R::unit(u32::from(after)) * weight;
        }
    }
}

fn common(a: &Range<usize>, b: &Range<usize>) -> Range<usize> {
    let start = a.start.max(b.start);
    start..a.end.min(b.end).max(start)
}

fn clear_beside(cells: &mut [Pixel], held: Option<&[bool]>) {
    for (cell, is_held) in cells.iter_mut().zip(held.unwrap_or_default()) {
        if !is_held {
            *cell = [0; 4];
        }
    }
}

/// The runs of cells of a line, which has `reach` more on both sides, that are equal to all within reach.
fn flat_runs(line: &[Pixel], reach: usize, runs: &mut Vec<Range<usize>>) {
    runs.clear();
    let mut start = 0;
    for run in line.chunk_by(|a, b| a == b) {
        if run.len() >= 2 * reach + SHORT_RUN {
            runs.push(start..start + run.len() - 2 * reach);
        }
        start += run.len();
    }
}

/// Counts of each column the pairs of equal neighbours that end here.
#[inline(never)]
fn count_equal(equal: &mut [u32], above: &[Pixel], below: &[Pixel]) {
    for ((equal, above), below) in equal.iter_mut().zip(above).zip(below) {
        let is_equal = u32::from_ne_bytes(*above) == u32::from_ne_bytes(*below);
        *equal = if is_equal { *equal + 1 } else { 0 };
    }
}

/// The runs among `columns` with so many pairs of equal neighbours.
fn flat_columns(equal: &[u32], columns: &Range<usize>, pairs: usize, runs: &mut Vec<Range<usize>>) {
    runs.clear();
    let is_flat = |equal: &u32| *equal as usize >= pairs;
    let mut start = columns.start;
    for run in equal[columns.clone()].chunk_by(|a, b| is_flat(a) == is_flat(b)) {
        if is_flat(&run[0]) && run.len() >= SHORT_RUN {
            runs.push(start..start + run.len());
        }
        start += run.len();
    }
}

/// Calls `job` with the parts of `columns` between the runs.
fn each_gap(columns: &Range<usize>, runs: &[Range<usize>], mut job: impl FnMut(Range<usize>)) {
    let mut start = columns.start;
    for run in runs.iter().map(|run| common(run, columns)) {
        if run.is_empty() {
            continue;
        }
        if start < run.start {
            job(start..run.start);
        }
        start = run.end;
    }
    if start < columns.end {
        job(start..columns.end);
    }
}
