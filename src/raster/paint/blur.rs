use std::ops::Range;

use tiny_skia::Pixmap;

use crate::error::DesignResult;
use crate::raster::{MemoryReservation, RequestMemoryBudget};

const MAX_RADIUS: usize = 256;
const LANES: usize = 32;
const ROW_BLOCK: usize = 8 * LANES;
const ROW_PAD: usize = ROW_BLOCK + 2 * MAX_RADIUS * 4;
const TILE_ROWS: usize = 64;
const TILE_PAD: usize = TILE_ROWS + 2 * MAX_RADIUS;
const MIN_TAPS_PER_WORKER: usize = 8 * 1024 * 1024;
const MAX_WORKERS: usize = 12;
const WORKER_SCRATCH_BYTES: usize =
    TILE_PAD * (size_of::<[f32; LANES]>() + size_of::<usize>()) + ROW_PAD * 5;

fn build_gaussian_kernel(sigma: f32) -> Vec<f32> {
    if !sigma.is_finite() || sigma <= 0.05 {
        return vec![1.0];
    }
    let radius = (sigma * 3.0).ceil().min(MAX_RADIUS as f32) as usize;
    let size = radius * 2 + 1;
    let mut kernel = Vec::with_capacity(size);
    let denom = 2.0 * sigma * sigma;
    let mut sum = 0.0_f32;
    for i in 0..size {
        let d = i as f32 - radius as f32;
        let w = (-(d * d) / denom).exp();
        kernel.push(w);
        sum += w;
    }
    if sum > 0.0 {
        for w in &mut kernel {
            *w /= sum;
        }
    }
    kernel
}

pub fn gaussian_blur_pixmap(
    pixmap: &mut Pixmap,
    sigma: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    let (w, h) = (pixmap.width() as usize, pixmap.height() as usize);
    blur_plane::<4>(pixmap.data_mut(), w, h, sigma, budget, auto_workers)
}

pub fn gaussian_blur_alpha(
    alpha: &mut [u8],
    width: u32,
    height: u32,
    sigma: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    let (w, h) = (width as usize, height as usize);
    if alpha.len() < w.saturating_mul(h) {
        return Ok(());
    }
    blur_plane::<1>(alpha, w, h, sigma, budget, auto_workers)
}

/// What the clips leave of a canvas.
#[derive(Debug, Clone, Copy)]
pub enum Coverage<'c> {
    Full,
    /// The alpha of the canvas says it.
    Alpha,
    /// One byte per pixel.
    Plane(&'c [u8]),
}

/// Columns that are blurred at a time.
const STRIP: usize = 128;

/// Blurs a premultiplied canvas of which parts are cut off, and divides it by its equally blurred coverage.
///
/// What lies beyond the edges weighs nothing. It works in place, strip by strip, and holds beside the canvas only the sums of one strip and the original columns that the next strip still reads.
pub fn blur_covered_pixmap(
    pixmap: &mut Pixmap,
    coverage: Coverage<'_>,
    sigma: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    let [w, h] = [pixmap.width() as usize, pixmap.height() as usize];
    let kernel = build_gaussian_kernel(sigma);
    let reach = kernel.len() / 2;
    let plane = match coverage {
        Coverage::Plane(plane) => Some(plane),
        Coverage::Full | Coverage::Alpha => None,
    };
    let strip = STRIP.min(w);
    let cells = strip * h;
    let covered_cells = if plane.is_some() { cells } else { 0 };
    let sums = cells * size_of::<[f32; 4]>() + covered_cells * size_of::<f32>();
    let _res = budget.try_reserve(sums + reach * h * 4 + (w + h) * size_of::<f32>())?;
    let mut colors = vec![[0.0_f32; 4]; cells];
    let mut covered = vec![[0.0_f32; 1]; covered_cells];
    // The columns to the left of the strip, as they were before their own strip was blurred.
    let mut left = vec![[0_u8; 4]; reach * h];
    let [across, down] = [w, h].map(|len| weights_inside(len, &kernel));
    let workers = auto_workers((w * h * 4).saturating_mul(kernel.len())).clamp(1, h.max(1));
    let rows = h.div_ceil(workers).max(1);

    for start in (0..w).step_by(strip) {
        let width = strip.min(w - start);
        let end = (start + width + reach).min(w);
        let pixels = pixmap.data().as_chunks::<4>().0;
        sum_across(
            &mut colors[..width * h],
            [width, rows],
            &kernel,
            |y, line| {
                line[..reach].copy_from_slice(&left[y * reach..][..reach]);
                line[reach..][..end - start].copy_from_slice(&pixels[y * w + start..y * w + end]);
            },
        );
        if let Some(plane) = plane {
            let plane = plane.as_chunks::<1>().0;
            let (first, skipped) = (start.saturating_sub(reach), reach.saturating_sub(start));
            sum_across(
                &mut covered[..width * h],
                [width, rows],
                &kernel,
                |y, line| {
                    line[skipped..][..end - first]
                        .copy_from_slice(&plane[y * w + first..y * w + end]);
                },
            );
        }
        for (kept, row) in left
            .chunks_exact_mut(reach.max(1))
            .zip(pixels.chunks_exact(w))
        {
            let shown = &row[start..start + width];
            kept.copy_within(width.min(reach).., 0);
            let new = &shown[width - width.min(reach)..];
            kept[reach - new.len()..].copy_from_slice(new);
        }
        let same = SameRows::of(&colors[..width * h], &covered, width);
        let data = pixmap.data_mut().as_chunks_mut::<4>().0;
        run_chunks(data, rows * w, |at, out| {
            let mut sums = vec![[0.0_f32; 4]; width];
            let mut covers = vec![[0.0_f32; 1]; if plane.is_some() { width } else { 0 }];
            let rows_here = at / w..(at + out.len()) / w;
            for (y, down) in down
                .iter()
                .enumerate()
                .take(rows_here.end)
                .skip(rows_here.start)
            {
                let row = y * w - at + start;
                if y * w > at && same.window_repeats(y, reach) {
                    out.copy_within(row - w..row - w + width, row);
                    continue;
                }
                let is_flat = same.window_is_flat(y, reach);
                sum_down(&colors[..width * h], &mut sums, y, &kernel, is_flat);
                if plane.is_some() {
                    sum_down(&covered[..width * h], &mut covers, y, &kernel, is_flat);
                }
                for (x, (px, sum)) in out[row..].iter_mut().zip(&sums).enumerate() {
                    let weight = match coverage {
                        Coverage::Full => 255.0 * across[start + x] * *down,
                        Coverage::Alpha => sum[3],
                        Coverage::Plane(_) => covers[x][0],
                    };
                    *px = divided(*sum, weight);
                }
            }
        });
    }
    Ok(())
}

/// Rows of a strip that need no sums of their own.
struct SameRows {
    /// By row, the last one up to it that differs from the one above.
    last_change: Vec<usize>,
    /// By row, how many up to it are not the same in every column.
    uneven: Vec<usize>,
}

impl SameRows {
    fn of(colors: &[[f32; 4]], covered: &[[f32; 1]], width: usize) -> Self {
        let count = colors.len() / width;
        let (mut last_change, mut uneven) = (vec![0; count], vec![0; count]);
        let is_flat = |y: usize| {
            is_even(&colors[y * width..][..width])
                && covered.get(y * width..(y + 1) * width).is_none_or(is_even)
        };
        let repeats = |y: usize| {
            let same = |row: usize| (row - 1) * width..row * width;
            let below = y * width..(y + 1) * width;
            colors[same(y)] == colors[below.clone()] && covered.get(same(y)) == covered.get(below)
        };
        for y in 0..count {
            let before = y.checked_sub(1);
            last_change[y] = match before {
                Some(before) if repeats(y) => last_change[before],
                _ => y,
            };
            uneven[y] = before.map_or(0, |before| uneven[before]) + usize::from(!is_flat(y));
        }
        Self {
            last_change,
            uneven,
        }
    }

    /// Whether row `y` reads the same as the one above, whose kernel sticks out as little.
    fn window_repeats(&self, y: usize, reach: usize) -> bool {
        let last = self.last_change.get(y + reach);
        y > reach && last.is_some_and(|last| *last < y - reach)
    }

    fn window_is_flat(&self, y: usize, reach: usize) -> bool {
        let last = (y + reach).min(self.uneven.len() - 1);
        let before = (y.saturating_sub(reach)).checked_sub(1);
        self.uneven[last] == before.map_or(0, |before| self.uneven[before])
    }
}

fn is_even<T: PartialEq>(row: &[T]) -> bool {
    row.windows(2).all(|two| two[0] == two[1])
}

/// The weight that a kernel keeps around each of `len` places.
fn weights_inside(len: usize, kernel: &[f32]) -> Vec<f32> {
    let reach = kernel.len() / 2;
    let weight = |at: usize| {
        let first = reach.saturating_sub(at);
        kernel[first..(reach + len - at).min(kernel.len())]
            .iter()
            .sum()
    };
    (0..len).map(weight).collect()
}

fn divided(sum: [f32; 4], weight: f32) -> [u8; 4] {
    if weight <= 0.0 {
        return [0; 4];
    }
    let [r, g, b, a] = sum.map(|sum| (sum.min(weight) / weight * 255.0 + 0.5) as u8);
    [r.min(a), g.min(a), b.min(a), a]
}

/// Sums along the rows of a strip; `load` fills the zeroed line of a row, which reaches beyond the strip on both sides.
fn sum_across<const C: usize>(
    out: &mut [[f32; C]],
    [width, rows]: [usize; 2],
    kernel: &[f32],
    load: impl Fn(usize, &mut [[u8; C]]) + Sync,
) {
    run_chunks(out, rows * width, |at, out| {
        let length = width + kernel.len() - 1;
        let (mut line, mut above) = (vec![[0_u8; C]; length], vec![[0_u8; C]; length]);
        for start in (0..out.len()).step_by(width) {
            std::mem::swap(&mut line, &mut above);
            line.fill([0; C]);
            load((at + start) / width, &mut line);
            if start > 0 && line == above {
                out.copy_within(start - width..start, start);
                continue;
            }
            let out = &mut out[start..start + width];
            out.fill([0.0; C]);
            if is_even(&line) {
                let sum = |c: usize| {
                    kernel
                        .iter()
                        .fold(0.0, |sum, w| sum + f32::from(line[0][c]) * w)
                };
                out.fill(std::array::from_fn(sum));
                continue;
            }
            for (k, weight) in kernel.iter().enumerate() {
                for (sum, bytes) in out.iter_mut().zip(&line[k..]) {
                    for c in 0..C {
                        sum[c] += f32::from(bytes[c]) * weight;
                    }
                }
            }
        }
    });
}

/// Sums along the columns of a strip for its row `y`; `is_flat` when no row in reach changes from column to column.
fn sum_down<const C: usize>(
    strip: &[[f32; C]],
    out: &mut [[f32; C]],
    y: usize,
    kernel: &[f32],
    is_flat: bool,
) {
    let (width, reach) = (out.len(), kernel.len() / 2);
    out.fill([0.0; C]);
    let rows = strip.chunks_exact(width).skip(y.saturating_sub(reach));
    // One column stands for all where every row is the same throughout.
    let summed = if is_flat { 1 } else { width };
    for (row, weight) in rows.zip(&kernel[reach.saturating_sub(y)..]) {
        for (sum, value) in out[..summed].iter_mut().zip(row) {
            for c in 0..C {
                sum[c] += value[c] * weight;
            }
        }
    }
    if is_flat {
        let sum = out[0];
        out.fill(sum);
    }
}

fn auto_workers(taps: usize) -> usize {
    static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let wanted = taps / MIN_TAPS_PER_WORKER;
    if cfg!(target_arch = "wasm32") || wanted < 2 {
        return 1;
    }
    let cores = *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, usize::from));
    wanted.min(cores).min(MAX_WORKERS)
}

/// Every sample adds its taps in kernel order without FMA, so output never depends on the split.
fn blur_plane<const C: usize>(
    data: &mut [u8],
    w: usize,
    h: usize,
    sigma: f32,
    budget: &RequestMemoryBudget,
    workers_for: impl Fn(usize) -> usize,
) -> DesignResult<()> {
    if !sigma.is_finite() || sigma <= 0.05 {
        return Ok(());
    }
    let kernel = build_gaussian_kernel(sigma);
    if kernel.len() < 3 {
        return Ok(());
    }
    let stride = w.saturating_mul(C);
    let len = stride.saturating_mul(h);
    let _res = budget.try_reserve(len)?;
    if len == 0 {
        return Ok(());
    }
    let data = &mut data[..len];
    let mut tmp = vec![0_u8; len];
    let wanted = workers_for(len.saturating_mul(kernel.len())).clamp(1, h);
    let (workers, _worker_res) = reserve_workers(budget, wanted);
    let rows_per_worker = h.div_ceil(workers);

    run_chunks(&mut tmp, rows_per_worker * stride, |start, out| {
        blur_rows::<C>(&data[start..start + out.len()], out, stride, &kernel);
    });
    run_chunks(data, rows_per_worker * stride, |start, out| {
        blur_cols(&tmp, out, start / stride, stride, h, &kernel);
    });
    Ok(())
}

/// Extra workers only change speed, so a tight budget runs fewer instead of failing the blur.
fn reserve_workers(
    budget: &RequestMemoryBudget,
    wanted: usize,
) -> (usize, Option<MemoryReservation>) {
    (2..=wanted)
        .rev()
        .find_map(|n| {
            let res = budget.try_reserve((n - 1) * WORKER_SCRATCH_BYTES).ok()?;
            Some((n, Some(res)))
        })
        .unwrap_or((1, None))
}

fn run_chunks<T: Send>(out: &mut [T], chunk_len: usize, job: impl Fn(usize, &mut [T]) + Sync) {
    if chunk_len >= out.len() {
        return job(0, out);
    }
    std::thread::scope(|scope| {
        let job = &job;
        let mut chunks = out.chunks_mut(chunk_len).enumerate();
        let own = chunks.next();
        for (i, chunk) in chunks {
            scope.spawn(move || job(i * chunk_len, chunk));
        }
        if let Some((_, chunk)) = own {
            job(0, chunk);
        }
    });
}

fn blur_rows<const C: usize>(src: &[u8], out: &mut [u8], stride: usize, kernel: &[f32]) {
    let reach = kernel.len() / 2 * C;
    let mut bytes = [0_u8; ROW_PAD];
    let mut lanes = [0.0_f32; ROW_PAD];
    for (y, row) in src.chunks_exact(stride).enumerate() {
        let (done, rest) = out.split_at_mut(y * stride);
        let dst = &mut rest[..stride];
        if y > 0 && row == &src[(y - 1) * stride..y * stride] {
            dst.copy_from_slice(&done[(y - 1) * stride..]);
            continue;
        }
        let Some(ink) = nonzero_extent(row) else {
            dst.fill(0);
            continue;
        };
        // Clamped edges repeat the border pixel, so ink there extends past the row.
        let ink_start = if ink.start < C { 0 } else { ink.start + reach };
        let ink_end = if ink.end + C > stride {
            usize::MAX
        } else {
            ink.end + reach
        };
        for (block, out_block) in dst.chunks_mut(ROW_BLOCK).enumerate() {
            let x0 = block * ROW_BLOCK;
            let padded = out_block.len() + 2 * reach;
            fill_padded_row::<C>(row, x0, reach, &mut bytes[..padded]);
            for (lane, &byte) in lanes.iter_mut().zip(&bytes[..padded]) {
                *lane = f32::from(byte);
            }
            for (i, out_lanes) in out_block.chunks_mut(LANES).enumerate() {
                let at = i * LANES;
                let window = &bytes[at..at + out_lanes.len() + 2 * reach];
                if window[C..] == window[..window.len() - C] {
                    fill_uniform::<C>(window, out_lanes, kernel);
                    continue;
                }
                let first = ink_start.saturating_sub(x0 + at + LANES - 1).div_ceil(C);
                let last = ink_end
                    .saturating_sub(x0 + at)
                    .div_ceil(C)
                    .min(kernel.len());
                let sums = accumulate(kernel, first..last, |k| &lanes[at + k * C..]);
                quantize(&sums, out_lanes);
            }
        }
    }
}

fn fill_padded_row<const C: usize>(row: &[u8], x0: usize, reach: usize, out: &mut [u8]) {
    let left = reach.saturating_sub(x0);
    let from = (x0 + left) - reach;
    let copied = (out.len() - left).min(row.len() - from);
    let (head, tail) = out.split_at_mut(left);
    let (body, tail) = tail.split_at_mut(copied);
    for px in head.as_chunks_mut::<C>().0 {
        px.copy_from_slice(&row[..C]);
    }
    body.copy_from_slice(&row[from..from + copied]);
    for px in tail.as_chunks_mut::<C>().0 {
        px.copy_from_slice(&row[row.len() - C..]);
    }
}

fn fill_uniform<const C: usize>(window: &[u8], out: &mut [u8], kernel: &[f32]) {
    let mut sums = [0.0_f32; LANES];
    for (sum, &byte) in sums.iter_mut().zip(&window[..C]) {
        let value = f32::from(byte);
        *sum = kernel.iter().fold(0.0, |acc, weight| acc + value * weight);
    }
    let mut px = [0_u8; C];
    quantize(&sums, &mut px);
    for (dst, src) in out.iter_mut().zip(px.iter().cycle()) {
        *dst = *src;
    }
}

struct Tile {
    lanes: [[f32; LANES]; TILE_PAD],
    last_change: [usize; TILE_PAD],
}

fn blur_cols(
    src: &[u8],
    out: &mut [u8],
    first_row: usize,
    stride: usize,
    h: usize,
    kernel: &[f32],
) {
    let radius = kernel.len() / 2;
    let mut tile = Tile {
        lanes: [[0.0; LANES]; TILE_PAD],
        last_change: [0; TILE_PAD],
    };
    for (t, out_tile) in out.chunks_mut(TILE_ROWS * stride).enumerate() {
        let y0 = first_row + t * TILE_ROWS;
        let rows = out_tile.len() / stride;
        let src_row = |i: usize| {
            let sy = (y0 + i).saturating_sub(radius).min(h - 1);
            &src[sy * stride..(sy + 1) * stride]
        };
        for x0 in (0..stride).step_by(LANES) {
            let x1 = (x0 + LANES).min(stride);
            let repeats_left = x1 - x0 == LANES
                && x0 > 0
                && (0..rows + 2 * radius).all(|i| {
                    let row = src_row(i);
                    row[x0..x1] == row[x0 - LANES..x0]
                });
            if repeats_left {
                for row in out_tile.chunks_exact_mut(stride) {
                    row.copy_within(x0 - LANES..x0, x0);
                }
                continue;
            }
            let ink = load_tile(&mut tile, rows + 2 * radius, |i| &src_row(i)[x0..x1]);
            for y in 0..rows {
                let at = y * stride + x0;
                if y > 0 && tile.last_change[y + 2 * radius] < y {
                    out_tile.copy_within(at - stride..at - stride + (x1 - x0), at);
                    continue;
                }
                let taps = ink.start.saturating_sub(y)..ink.end.saturating_sub(y).min(kernel.len());
                let sums = accumulate(kernel, taps, |k| &tile.lanes[y + k]);
                quantize(&sums, &mut out_tile[at..at + (x1 - x0)]);
            }
        }
    }
}

/// Loads the padded column strip and returns the rows that hold any non-zero sample.
fn load_tile<'s>(tile: &mut Tile, rows: usize, src: impl Fn(usize) -> &'s [u8]) -> Range<usize> {
    let mut ink = 0..0;
    let mut changed_at = 0;
    for i in 0..rows {
        let row = src(i);
        if i > 0 && row == src(i - 1) {
            tile.lanes[i] = tile.lanes[i - 1];
        } else {
            changed_at = i;
            for (lane, &byte) in tile.lanes[i].iter_mut().zip(row) {
                *lane = f32::from(byte);
            }
        }
        tile.last_change[i] = changed_at;
        if row != &[0_u8; LANES][..row.len()] {
            if ink.is_empty() {
                ink.start = i;
            }
            ink.end = i + 1;
        }
    }
    ink
}

#[inline(always)]
fn accumulate<'s>(
    kernel: &[f32],
    taps: Range<usize>,
    src: impl Fn(usize) -> &'s [f32],
) -> [f32; LANES] {
    let mut acc = [0.0_f32; LANES];
    if taps.is_empty() {
        return acc;
    }
    let mut k = taps.start;
    let (groups, rest) = kernel[taps].as_chunks::<4>();
    for w in groups {
        let [a, b, c, d] = [k, k + 1, k + 2, k + 3].map(|k| &src(k)[..LANES]);
        for i in 0..LANES {
            acc[i] = (((acc[i] + a[i] * w[0]) + b[i] * w[1]) + c[i] * w[2]) + d[i] * w[3];
        }
        k += 4;
    }
    for &w in rest {
        let a = &src(k)[..LANES];
        for i in 0..LANES {
            acc[i] += a[i] * w;
        }
        k += 1;
    }
    acc
}

/// `sum.round().clamp(0.0, 255.0)` for non-negative sums, without the per-sample libm call.
#[inline(always)]
fn quantize(sums: &[f32; LANES], out: &mut [u8]) {
    let mut rounded = [0_u8; LANES];
    for (dst, &sum) in rounded.iter_mut().zip(sums) {
        let whole = sum as i32;
        let up = i32::from(sum - whole as f32 >= 0.5);
        *dst = (whole + up).min(255) as u8;
    }
    out.copy_from_slice(&rounded[..out.len()]);
}

fn nonzero_extent(row: &[u8]) -> Option<Range<usize>> {
    let zeros = [0_u8; 64];
    let has_ink = |chunk: &[u8]| chunk != &zeros[..chunk.len()];
    let blocks = row.len().div_ceil(64);
    let block = |i: usize| &row[i * 64..((i + 1) * 64).min(row.len())];
    let first = (0..blocks).find(|&i| has_ink(block(i)))?;
    let last = (first..blocks).rev().find(|&i| has_ink(block(i)))?;
    let start = first * 64 + block(first).iter().position(|&b| b != 0)?;
    let end = last * 64 + block(last).iter().rposition(|&b| b != 0)? + 1;
    Some(start..end)
}

#[cfg(test)]
#[path = "blur_tests.rs"]
mod tests;
