//! Whole-row steps of the progressive blur, each bit for bit what `sampled`, `gaussian_weight` and `div_exact` give for one value.

use super::super::FigmaRounding;
use super::super::lattice::CanvasStep;
use super::super::sampler::STEP;
use super::super::store::{STORE_LEVELS, store_level};
use super::{LEVEL_SLACK, MAX_TAPS, gaussian_weight};
use crate::ir::BlurKernel;

pub(in crate::raster::exact) type Texel = [u8; 4];
pub(in crate::raster::exact) type Light = [f32; 4];

/// The dropped bits of an f32 that keeps the 11 significant bits of a half float.
const HALF_DROPPED: u32 = (1 << 13) - 1;

// Loops over rows are not inlined: only as arguments are their slices known not to overlap, which lets them run on four lanes.

/// `unit_color(read, mode)`, for all of a row.
pub(in crate::raster::exact) trait Reader {
    fn unit(read: u32) -> f32;
}

pub(in crate::raster::exact) struct Export;
pub(in crate::raster::exact) struct Plugin;

impl Reader for Export {
    #[inline(always)]
    fn unit(read: u32) -> f32 {
        // As an f32 these two quotients lie on a tie, which goes up, as in `half_float`.
        let read = read + u32::from((read | 64) == 65_519);
        let bits = (read as i32 as f32).to_bits() + (HALF_DROPPED / 2 + 1);
        f32::from_bits(bits & !HALF_DROPPED) * STEP
    }
}

impl Reader for Plugin {
    #[inline(always)]
    fn unit(read: u32) -> f32 {
        let read = read as i32 as f32;
        read * STEP + (read * (STEP * STEP) + read * (STEP * STEP * STEP))
    }
}

/// Two rows of bytes, the second one weighed by `share` out of 256.
#[inline(never)]
pub(in crate::raster::exact) fn mix_rows(
    out: &mut [[u16; 4]],
    near: &[Texel],
    next: &[Texel],
    share: u32,
) {
    let out = out.as_flattened_mut();
    let near = near.as_flattened();
    if share == 0 {
        for (out, near) in out.iter_mut().zip(near) {
            *out = u16::from(*near) * 256;
        }
        return;
    }
    let (kept, share) = (256 - share as u16, share as u16);
    for ((out, near), next) in out.iter_mut().zip(near).zip(next.as_flattened()) {
        *out = u16::from(*near) * kept + u16::from(*next) * share;
    }
}

#[cfg(test)]
std::thread_local! {
    /// Texels that `read_row` gave on this thread, to hold the work of a blur to a bound without a clock.
    pub(super) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a sampler reads `share` parts out of 256 after each texel of a mixed row, which holds one texel more than `out`.
pub(super) fn read_row(out: &mut [Light], mixed: &[[u16; 4]], share: u32, mode: FigmaRounding) {
    #[cfg(test)]
    READS.set(READS.get() + out.len());
    match mode {
        FigmaRounding::Export => read_row_as::<Export>(out, mixed, share),
        FigmaRounding::Plugin => read_row_as::<Plugin>(out, mixed, share),
    }
}

#[inline(never)]
fn read_row_as<R: Reader>(out: &mut [Light], mixed: &[[u16; 4]], share: u32) {
    let count = out.len();
    let out = out.as_flattened_mut();
    let near = mixed[..count].as_flattened();
    if share == 0 {
        for (out, near) in out.iter_mut().zip(near) {
            // `linear_read(near * 256)`
            *out = R::unit((u32::from(*near) * 257 + 0x80) >> 8);
        }
        return;
    }
    let next = mixed[1..=count].as_flattened();
    let kept = 256 - share;
    for ((out, near), next) in out.iter_mut().zip(near).zip(next) {
        let parts = u32::from(*near) * kept + u32::from(*next) * share;
        *out = R::unit((parts * 257 + 0x8000) >> 16);
    }
}

/// Weights of the taps `distance` cells away for cells with these radii; 0 where the radius ends before.
#[inline(never)]
pub(super) fn weigh(out: &mut [f32], reaches: &Reaches<'_>, distance: usize) {
    let away = distance as f32;
    match reaches.kernel {
        BlurKernel::Tent => {
            for (out, radius) in out.iter_mut().zip(reaches.radii) {
                *out = (radius - away).max(0.0);
            }
        }
        BlurKernel::Gaussian => {
            let mut last = (f32::NAN, 0.0);
            for ((out, inverse), taps) in out.iter_mut().zip(reaches.inverses).zip(reaches.taps) {
                // Along the lines of an upright axis all radii are the same.
                if *inverse != last.0 {
                    last = (*inverse, gaussian_weight(away * inverse));
                }
                *out = if usize::from(*taps) >= distance {
                    last.1
                } else {
                    0.0
                };
            }
        }
    }
}

/// The radii of neighbouring cells, with what hangs on them.
pub(super) struct Reaches<'r> {
    pub(super) kernel: BlurKernel,
    pub(super) radii: &'r [f32],
    pub(super) inverses: &'r [f32],
    pub(super) taps: &'r [u8],
}

/// Taps to each side of a cell with this radius.
#[inline]
pub(super) fn taps_of(radius: f32) -> u8 {
    if radius <= 1.0 {
        0
    } else {
        ((radius.ceil() as i32) - 1).min(MAX_TAPS as i32) as u8
    }
}

/// Adds both looks of a pair, weighed, to the sums.
#[inline(never)]
pub(super) fn add_pair(sums: &mut [Light], before: &[Light], after: &[Light], weights: &[f32]) {
    for (((sum, before), after), weight) in sums.iter_mut().zip(before).zip(after).zip(weights) {
        for channel in 0..4 {
            sum[channel] += (before[channel] + after[channel]) * weight;
        }
    }
}

/// Adds one look, weighed, to the sums.
#[inline(never)]
pub(super) fn add_one(sums: &mut [Light], read: &[Light], weights: &[f32]) {
    for ((sum, read), weight) in sums.iter_mut().zip(read).zip(weights) {
        for channel in 0..4 {
            sum[channel] += read[channel] * weight;
        }
    }
}

/// `store` of the quotients of sums and weights; both are 0 or far above the smallest normal f32, so `/` is `div_exact`.
#[inline(never)]
pub(in crate::raster::exact) fn divide_row(out: &mut [Texel], sums: &[Light], weights: &[f32]) {
    for ((out, sum), weight) in out.iter_mut().zip(sums).zip(weights) {
        let mut levels = [0_i32; 4];
        for channel in 0..4 {
            let part = (sum[channel] * LEVEL_SLACK).min(*weight) / weight;
            levels[channel] = (part * STORE_LEVELS as f32) as i32;
        }
        *out = levels.map(|level| store_level(level as u32));
    }
}

/// What the texels of a canvas row read between two cells each of a mixed row.
pub(in crate::raster::exact) fn read_pairs<'s>(
    out: &mut [Light],
    mixed: &[[u16; 4]],
    steps: impl Iterator<Item = &'s CanvasStep>,
    pass: usize,
    mode: FigmaRounding,
) {
    match mode {
        FigmaRounding::Export => read_pairs_as::<Export>(out, mixed, steps, pass),
        FigmaRounding::Plugin => read_pairs_as::<Plugin>(out, mixed, steps, pass),
    }
}

/// Texels whose reads are gathered before they are worked out together.
pub(super) const GATHERED: usize = 16;

#[inline(never)]
fn read_pairs_as<'s, R: Reader>(
    out: &mut [Light],
    mixed: &[[u16; 4]],
    mut steps: impl Iterator<Item = &'s CanvasStep>,
    pass: usize,
) {
    for out in out.chunks_mut(GATHERED) {
        let mut near = [[0_u16; 4]; GATHERED];
        let mut next = [[0_u16; 4]; GATHERED];
        let mut shares = [[0_u16; 4]; GATHERED];
        for (at, step) in steps.by_ref().take(out.len()).enumerate() {
            let low = step.low as usize;
            [near[at], next[at]] = [mixed[low], mixed[low + 1]];
            shares[at] = [step.shares[pass] as u16; 4];
        }
        let mut read = [[0.0; 4]; GATHERED];
        let pairs = near.as_flattened().iter().zip(next.as_flattened());
        let pairs = pairs.zip(shares.as_flattened());
        for (out, ((near, next), share)) in read.as_flattened_mut().iter_mut().zip(pairs) {
            let share = u32::from(*share);
            let parts = u32::from(*near) * (256 - share) + u32::from(*next) * share;
            *out = R::unit((parts * 257 + 0x8000) >> 16);
        }
        out.copy_from_slice(&read[..out.len()]);
    }
}

/// Adds the sharp picture and what is `blurred`, by the `weights` of the first one; `near` and `next` are its columns with 3 of 4 parts and with 1, in quarters of a byte.
pub(super) fn add_sharp(
    sums: &mut [Light],
    [near, next]: [&[[u16; 4]; GATHERED]; 2],
    blurred: &[Light],
    weights: &[f32; GATHERED],
    mode: FigmaRounding,
) {
    match mode {
        FigmaRounding::Export => add_sharp_as::<Export>(sums, near, next, blurred, weights),
        FigmaRounding::Plugin => add_sharp_as::<Plugin>(sums, near, next, blurred, weights),
    }
}

#[inline(never)]
fn add_sharp_as<R: Reader>(
    sums: &mut [Light],
    near: &[[u16; 4]; GATHERED],
    next: &[[u16; 4]; GATHERED],
    blurred: &[Light],
    weights: &[f32; GATHERED],
) {
    let mut own = [[0.0; 4]; GATHERED];
    let pairs = near.as_flattened().iter().zip(next.as_flattened());
    for (own, (near, next)) in own.as_flattened_mut().iter_mut().zip(pairs) {
        // `linear_read` of these parts times 4096
        let parts = 3 * u32::from(*near) + u32::from(*next);
        *own = R::unit((parts * 257 + 8) >> 4);
    }
    for (((sum, own), blurred), weight) in sums.iter_mut().zip(&own).zip(blurred).zip(weights) {
        let rest = 1.0 - weight;
        for channel in 0..4 {
            sum[channel] += own[channel] * weight + blurred[channel] * rest;
        }
    }
}
