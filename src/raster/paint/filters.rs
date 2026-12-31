use std::collections::VecDeque;

use tiny_skia::{Mask, Pixmap};

use super::fill::mixed;
use crate::error::DesignResult;
use crate::ir::{BlendMode, FigmaRounding};
use crate::raster::RequestMemoryBudget;
use crate::raster::exact::{blend, blend_layer, fade_seeded, over, over_row, store};

/// Blends `src` as a fill or a shadow, whose source is stored before it is blended.
pub fn composite_custom_blend(
    dst: &mut Pixmap,
    src: &Pixmap,
    offset_x: i32,
    offset_y: i32,
    opacity: f32,
    (mode, rounding): (BlendMode, FigmaRounding),
    mask: Option<&Mask>,
) {
    let stored: [u8; 256] =
        std::array::from_fn(|byte| store(byte as f32 / 255.0 * opacity.clamp(0.0, 1.0)));
    composite_pixels(
        dst,
        src,
        [offset_x, offset_y],
        mask,
        Empty::Skipped,
        |source, below| {
            blend(
                mode,
                source.map(|byte| stored[usize::from(byte)]),
                below,
                rounding,
            )
        },
    );
}

/// Draws a closed layer at `corner` of the canvas below it.
pub(crate) fn composite_layer(
    dst: &mut Pixmap,
    layer: &Pixmap,
    corner: [i32; 2],
    (opacity, mode, rounding): (f32, BlendMode, FigmaRounding),
    mask: Option<&Mask>,
) {
    if mode == BlendMode::PassThrough {
        let fade = store(opacity);
        lay_over(dst, layer, corner, mask, fade == 255, |source, below| {
            fade_seeded(over(source, below), below, fade)
        });
        return;
    }
    if mode == BlendMode::Normal {
        let nothing = [0; 4];
        let stored: [u8; 256] = std::array::from_fn(|byte| {
            blend_layer(mode, [byte as u8; 4], opacity, nothing, rounding)[0]
        });
        let mut bytes = (0..).zip(stored);
        let is_whole = bytes.all(|(byte, stored)| byte == usize::from(stored));
        lay_over(dst, layer, corner, mask, is_whole, |source, below| {
            over(source.map(|byte| stored[usize::from(byte)]), below)
        });
        return;
    }
    composite_pixels(dst, layer, corner, mask, Empty::Skipped, |source, below| {
        blend_layer(mode, source, opacity, below, rounding)
    });
}

/// `composite_pixels` for a layer that `is_whole` if `blended` is no more than `over`; runs that nothing covers in part then go by the row.
fn lay_over(
    dst: &mut Pixmap,
    layer: &Pixmap,
    corner: [i32; 2],
    mask: Option<&Mask>,
    is_whole: bool,
    blended: impl Fn([u8; 4], [u8; 4]) -> [u8; 4],
) {
    let coverage = coverage_of(dst, mask);
    each_run_below(dst, layer, corner, |first, run, targets| {
        if is_empty(run) {
            return;
        }
        let covered = coverage.map(|data| &data[first..first + run.len()]);
        if is_whole && covered.is_none_or(|run| run.iter().all(|covered| *covered == 255)) {
            over_row(run, targets);
        } else {
            blend_run(run, targets, covered, Empty::Skipped, &blended);
        }
    });
}

/// What an empty pixel does to the one below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Empty {
    Skipped,
    Blended,
}

/// Empty pixels are left out in runs of this length, because most of a layer is empty.
const EMPTY_RUN: usize = 16;

/// Calls `job` with runs of [`EMPTY_RUN`] pixels at most of `src` and those of `dst` below them, and where in `dst` these begin.
fn each_run_below(
    dst: &mut Pixmap,
    src: &Pixmap,
    [offset_x, offset_y]: [i32; 2],
    mut job: impl FnMut(usize, &[[u8; 4]], &mut [[u8; 4]]),
) {
    let size = |pixmap: &Pixmap| [pixmap.width() as i32, pixmap.height() as i32];
    let ([dst_w, dst_h], [src_w, src_h]) = (size(dst), size(src));
    let (left, right) = (offset_x.max(0), offset_x.saturating_add(src_w).min(dst_w));
    let (top, bottom) = (offset_y.max(0), offset_y.saturating_add(src_h).min(dst_h));
    if left >= right || top >= bottom {
        return;
    }
    let count = (right - left) as usize;
    let sources = src.data().as_chunks::<4>().0;
    let targets = dst.data_mut().as_chunks_mut::<4>().0;
    for y in top..bottom {
        let from = ((y - offset_y) * src_w + (left - offset_x)) as usize;
        let to = (y * dst_w + left) as usize;
        let row = sources[from..from + count].chunks(EMPTY_RUN);
        let below = targets[to..to + count].chunks_mut(EMPTY_RUN);
        for ((first, run), below) in (to..).step_by(EMPTY_RUN).zip(row).zip(below) {
            job(first, run, below);
        }
    }
}

/// Replaces every pixel under one of `src` with what `blended` gives for both, as far as `mask` covers it.
pub(crate) fn composite_pixels(
    dst: &mut Pixmap,
    src: &Pixmap,
    corner: [i32; 2],
    mask: Option<&Mask>,
    empty: Empty,
    blended: impl Fn([u8; 4], [u8; 4]) -> [u8; 4],
) {
    let coverage = coverage_of(dst, mask);
    each_run_below(dst, src, corner, |first, run, targets| {
        if empty == Empty::Blended || !is_empty(run) {
            let covered = coverage.map(|data| &data[first..first + run.len()]);
            blend_run(run, targets, covered, empty, &blended);
        }
    });
}

/// The bytes of a mask as large as `dst`.
fn coverage_of<'m>(dst: &Pixmap, mask: Option<&'m Mask>) -> Option<&'m [u8]> {
    let size = [dst.width(), dst.height()];
    let mask = mask.filter(|mask| [mask.width(), mask.height()] == size);
    mask.map(Mask::data)
}

fn blend_run(
    run: &[[u8; 4]],
    targets: &mut [[u8; 4]],
    covered: Option<&[u8]>,
    empty: Empty,
    blended: impl Fn([u8; 4], [u8; 4]) -> [u8; 4],
) {
    for (at, (source, target)) in run.iter().zip(targets).enumerate() {
        let covered = covered.map_or(255, |covered| covered[at]);
        if covered == 0 || (empty == Empty::Skipped && *source == [0; 4]) {
            continue;
        }
        *target = mixed(blended(*source, *target), *target, covered);
    }
}

fn is_empty(run: &[[u8; 4]]) -> bool {
    run == &[[0; 4]; EMPTY_RUN][..run.len()]
}

fn sliding_extrema_1d(
    len: usize,
    radius: usize,
    dilate: bool,
    deque: &mut VecDeque<(usize, u8)>,
    mut get: impl FnMut(usize) -> u8,
    mut set: impl FnMut(usize, u8),
) {
    if len == 0 {
        return;
    }
    if radius >= len - 1 {
        let mut best = if dilate { 0_u8 } else { 255_u8 };
        for i in 0..len {
            let v = get(i);
            best = if dilate { best.max(v) } else { best.min(v) };
        }
        for i in 0..len {
            set(i, best);
        }
        return;
    }
    deque.clear();
    for j in 0..radius {
        let v = get(j);
        while let Some(&(_, back)) = deque.back() {
            if (dilate && back <= v) || (!dilate && back >= v) {
                deque.pop_back();
            } else {
                break;
            }
        }
        deque.push_back((j, v));
    }
    for i in 0..len {
        let right = i + radius;
        if right < len {
            let v = get(right);
            while let Some(&(_, back)) = deque.back() {
                if (dilate && back <= v) || (!dilate && back >= v) {
                    deque.pop_back();
                } else {
                    break;
                }
            }
            deque.push_back((right, v));
        }
        let left = i.saturating_sub(radius);
        while let Some(&(front_idx, _)) = deque.front() {
            if front_idx < left {
                deque.pop_front();
            } else {
                break;
            }
        }
        if let Some(&(_, v)) = deque.front() {
            set(i, v);
        }
    }
}

pub fn dilate_or_erode_alpha(
    alpha: &mut [u8],
    width: u32,
    height: u32,
    spread_px: i32,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    if spread_px == 0 {
        return Ok(());
    }
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        return Ok(());
    }
    let len = w.saturating_mul(h);
    if alpha.len() < len {
        return Ok(());
    }
    let radius = spread_px.unsigned_abs() as usize;
    let dilate = spread_px > 0;
    let _res = budget.try_reserve(len)?;
    let mut tmp = vec![0_u8; len];
    let need_deque = radius < w - 1 || radius < h - 1;
    let mut deque = if need_deque {
        let cap = radius.saturating_mul(2).saturating_add(1).min(w.max(h));
        VecDeque::with_capacity(cap)
    } else {
        VecDeque::new()
    };

    for y in 0..h {
        let row = y * w;
        let src_row = &alpha[row..row + w];
        let dst_row = &mut tmp[row..row + w];
        sliding_extrema_1d(
            w,
            radius,
            dilate,
            &mut deque,
            |x| src_row[x],
            |x, v| dst_row[x] = v,
        );
    }
    for x in 0..w {
        sliding_extrema_1d(
            h,
            radius,
            dilate,
            &mut deque,
            |y| tmp[y * w + x],
            |y, v| alpha[y * w + x] = v,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layer_laid_over_by_rows_equals_its_single_pixels() {
        let noise = |at: usize| (at.wrapping_mul(2_654_435_761) >> 7) as u8;
        let picture = |[width, height]: [u32; 2], seed: usize| {
            let mut picture = Pixmap::new(width, height).unwrap();
            let pixels = picture.data_mut().as_chunks_mut::<4>().0;
            for (at, pixel) in pixels.iter_mut().enumerate() {
                let alpha = [0, 255, noise(at + seed)][at / 23 % 3];
                *pixel = [1, 2, 3]
                    .map(|c| noise(at * 5 + c + seed).min(alpha))
                    .into_iter()
                    .chain([alpha])
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap();
            }
            picture
        };
        let below = picture([75, 40], 11);
        let layer = picture([61, 44], 97);
        let mut mask = Mask::new(75, 40).unwrap();
        for (at, covered) in mask.data_mut().iter_mut().enumerate() {
            *covered = [255, 255, noise(at), 0][at / 40 % 4];
        }
        let rounding = FigmaRounding::Export;
        for mode in [BlendMode::PassThrough, BlendMode::Normal] {
            for opacity in [1.0, 0.999, 0.4, 0.0] {
                for corner in [[0, 0], [-7, 5], [30, -9], [200, 0]] {
                    for mask in [None, Some(&mask)] {
                        let (mut found, mut want) = (below.clone(), below.clone());
                        composite_layer(
                            &mut found,
                            &layer,
                            corner,
                            (opacity, mode, rounding),
                            mask,
                        );
                        composite_pixels(
                            &mut want,
                            &layer,
                            corner,
                            mask,
                            Empty::Skipped,
                            |source, below| {
                                if mode == BlendMode::Normal {
                                    blend_layer(mode, source, opacity, below, rounding)
                                } else {
                                    fade_seeded(over(source, below), below, store(opacity))
                                }
                            },
                        );
                        assert!(found.data() == want.data(), "{mode:?} {opacity} {corner:?}");
                    }
                }
            }
        }
    }
}
