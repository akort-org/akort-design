use std::collections::VecDeque;

use tiny_skia::{Mask, Pixmap};

use super::fill::mixed;
use crate::error::DesignResult;
use crate::ir::{BlendMode, FigmaRounding, ImageFilters};
use crate::raster::RequestMemoryBudget;
use crate::raster::exact::{blend, blend_layer, over, store};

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
    if matches!(mode, BlendMode::Normal | BlendMode::PassThrough) {
        let nothing = [0; 4];
        let stored: [u8; 256] = std::array::from_fn(|byte| {
            blend_layer(mode, [byte as u8; 4], opacity, nothing, rounding)[0]
        });
        composite_pixels(dst, layer, corner, mask, Empty::Skipped, |source, below| {
            over(source.map(|byte| stored[usize::from(byte)]), below)
        });
        return;
    }
    composite_pixels(dst, layer, corner, mask, Empty::Skipped, |source, below| {
        blend_layer(mode, source, opacity, below, rounding)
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

/// Replaces every pixel under one of `src` with what `blended` gives for both, as far as `mask` covers it.
pub(crate) fn composite_pixels(
    dst: &mut Pixmap,
    src: &Pixmap,
    [offset_x, offset_y]: [i32; 2],
    mask: Option<&Mask>,
    empty: Empty,
    blended: impl Fn([u8; 4], [u8; 4]) -> [u8; 4],
) {
    let size = |pixmap: &Pixmap| [pixmap.width() as i32, pixmap.height() as i32];
    let ([dst_w, dst_h], [src_w, src_h]) = (size(dst), size(src));
    let (left, right) = (offset_x.max(0), offset_x.saturating_add(src_w).min(dst_w));
    let (top, bottom) = (offset_y.max(0), offset_y.saturating_add(src_h).min(dst_h));
    if left >= right || top >= bottom {
        return;
    }
    let mask = mask.filter(|mask| [mask.width() as i32, mask.height() as i32] == [dst_w, dst_h]);
    let coverage = mask.map(Mask::data);
    let sources = src.data().as_chunks::<4>().0;
    let targets = dst.data_mut().as_chunks_mut::<4>().0;
    for y in top..bottom {
        let from = ((y - offset_y) * src_w + (left - offset_x)) as usize;
        let to = (y * dst_w + left) as usize..(y * dst_w + right) as usize;
        let row = &sources[from..from + to.len()];
        for (first, run) in to.step_by(EMPTY_RUN).zip(row.chunks(EMPTY_RUN)) {
            let skips = empty == Empty::Skipped;
            if skips && run == &[[0; 4]; EMPTY_RUN][..run.len()] {
                continue;
            }
            for (at, source) in (first..).zip(run) {
                let covered = coverage.map_or(255, |data| data[at]);
                if covered == 0 || (skips && *source == [0; 4]) {
                    continue;
                }
                let below = targets[at];
                targets[at] = mixed(blended(*source, below), below, covered);
            }
        }
    }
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

/// The settings of image filters that change something, as part of a cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FilterKey([u32; 7]);

impl FilterKey {
    /// `None` for filters that leave every texel as it is.
    pub(crate) fn new(filters: ImageFilters) -> Option<Self> {
        let values = [
            filters.exposure,
            filters.contrast,
            filters.saturation,
            filters.temperature,
            filters.tint,
            filters.highlights,
            filters.shadows,
        ];
        let changes = values.iter().any(|&value| value != 0.0);
        changes.then(|| Self(values.map(f32::to_bits)))
    }
}

/// Applies filters to straight texels; clear ones stay as they are.
pub(crate) fn filter_texels(texels: &mut [[u8; 4]], filters: FilterKey) {
    let [
        exposure,
        contrast,
        saturation,
        temperature,
        tint,
        highlights,
        shadows,
    ] = filters.0.map(f32::from_bits);
    let exposure_mul = 2.0_f32.powf(exposure.clamp(-4.0, 4.0));
    let contrast_mul = (1.0 + contrast.clamp(-1.0, 1.0)).max(0.0);
    let sat_mul = (1.0 + saturation.clamp(-1.0, 1.0)).max(0.0);
    let temp = temperature.clamp(-1.0, 1.0) * 0.15;
    let tint = tint.clamp(-1.0, 1.0) * 0.15;
    let highlights = highlights.clamp(-1.0, 1.0) * 0.25;
    let shadows = shadows.clamp(-1.0, 1.0) * 0.25;

    for [red, green, blue, alpha] in texels {
        if *alpha == 0 {
            continue;
        }
        let exposed = |channel: u8| f32::from(channel) / 255.0 * exposure_mul;
        let contrasted = |channel: u8| (exposed(channel) - 0.5) * contrast_mul + 0.5;
        let [r, g, b] = [*red, *green, *blue].map(contrasted);
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let light = if luma > 0.5 {
            highlights * ((luma - 0.5) * 2.0)
        } else {
            shadows * ((0.5 - luma) * 2.0)
        };
        let finished = |value: f32, shift: f32| {
            let value = luma + (value - luma) * sat_mul + shift + light;
            (value.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        *red = finished(r, temp);
        *green = finished(g, tint);
        *blue = finished(b, -temp);
    }
}
