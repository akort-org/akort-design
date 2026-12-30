use crate::error::{DesignError, DesignResult};
use crate::ir::{DiffOptions, PixelDiffReport, RgbaImage};
use crate::limits::{MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, ReservationHandle};
use crate::raster::{PngCompression, RequestMemoryBudget, encode_rgba_png_reported};
use crate::traits::PixelComparator;

const LUMA_R: f64 = 0.29889531;
const LUMA_G: f64 = 0.58662247;
const LUMA_B: f64 = 0.11448223;

/// Default [`PixelComparator`] implementation delegating to [`diff_rgba_with_bounds`] with default [`RequestMemoryBudget`].
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultPixelComparator;

/// Inclusive pixel bounding box `(min_x..=max_x, min_y..=max_y)` enclosing all non-ignored differing pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffBounds {
    /// Leftmost differing pixel column (0-based).
    pub min_x: u32,
    /// Topmost differing pixel row (0-based).
    pub min_y: u32,
    /// Rightmost differing pixel column (0-based, inclusive).
    pub max_x: u32,
    /// Bottommost differing pixel row (0-based, inclusive).
    pub max_y: u32,
}

impl PixelComparator for DefaultPixelComparator {
    fn diff_rgba(
        &self,
        a: &RgbaImage,
        b: &RgbaImage,
        opts: DiffOptions,
    ) -> DesignResult<PixelDiffReport> {
        let budget = RequestMemoryBudget::default();
        let (report, _) = diff_rgba_with_bounds(a, b, opts, &budget)?;
        Ok(report)
    }
}

/// Compares two RGBA images under `opts` and `budget`, returning the normalized [`PixelDiffReport`].
///
/// # Errors
/// Returns [`DesignError::InvalidParams`] on mismatched/zero dimensions, wrong buffer lengths, or
/// threshold outside `0.0..=1.0`, or [`DesignError::LimitExceeded`] on image edge, decoded byte,
/// or memory budget limits.
pub fn diff_rgba_with_budget(
    a: &RgbaImage,
    b: &RgbaImage,
    opts: DiffOptions,
    budget: &RequestMemoryBudget,
) -> DesignResult<PixelDiffReport> {
    let (report, _) = diff_rgba_with_bounds(a, b, opts, budget)?;
    Ok(report)
}

/// Compares two RGBA images using YIQ color delta, optional AA filtering, and 11x11 integral-image SSIM, returning the report and optional differing [`DiffBounds`].
///
/// # Errors
/// Returns the same parameter and limit errors as [`diff_rgba_with_budget`].
pub fn diff_rgba_with_bounds(
    a: &RgbaImage,
    b: &RgbaImage,
    opts: DiffOptions,
    budget: &RequestMemoryBudget,
) -> DesignResult<(PixelDiffReport, Option<DiffBounds>)> {
    diff_rgba_with_bounds_precharged(a, b, false, false, opts, budget)
}

/// Same as [`diff_rgba_with_bounds`], skipping duplicate `budget` reservations for `a` and/or `b` when already accounted for in their `budget_guard`.
///
/// When `opts.threshold == 0.0 && !opts.ignore_aa`, runs in exact RGBA byte comparison mode.
/// When `opts.include_diff_image` is `true`, encodes a PNG with differing pixels in red (`#ff0000`),
/// ignored AA pixels in amber (`#ffbf00`), and unchanged pixels as dimmed grayscale.
///
/// # Errors
/// Returns [`DesignError::InvalidParams`] or [`DesignError::LimitExceeded`].
pub fn diff_rgba_with_bounds_precharged(
    a: &RgbaImage,
    b: &RgbaImage,
    a_precharged: bool,
    b_precharged: bool,
    opts: DiffOptions,
    budget: &RequestMemoryBudget,
) -> DesignResult<(PixelDiffReport, Option<DiffBounds>)> {
    if a.width != b.width || a.height != b.height {
        return Err(DesignError::InvalidParams(format!(
            "image dimensions mismatch: {}x{} vs {}x{}",
            a.width, a.height, b.width, b.height
        )));
    }
    if a.width == 0 || a.height == 0 {
        return Err(DesignError::InvalidParams(
            "image dimensions must be non-zero".to_owned(),
        ));
    }
    if !opts.threshold.is_finite() || !(0.0..=1.0).contains(&opts.threshold) {
        return Err(DesignError::InvalidParams(format!(
            "invalid diff threshold {}: expected finite value in 0.0..=1.0",
            opts.threshold
        )));
    }

    let w = a.width;
    let h = a.height;
    if w > MAX_IMAGE_EDGE || h > MAX_IMAGE_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_EDGE",
            actual: u64::from(w.max(h)),
            max: u64::from(MAX_IMAGE_EDGE),
        });
    }
    let total_pixels = u64::from(w) * u64::from(h);
    let expected_bytes = usize::try_from(total_pixels)
        .ok()
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| {
            DesignError::InvalidParams("image byte length overflows usize".to_owned())
        })?;
    if expected_bytes > MAX_IMAGE_DECODED_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_DECODED_BYTES",
            actual: expected_bytes as u64,
            max: MAX_IMAGE_DECODED_BYTES as u64,
        });
    }
    if a.pixels.len() != expected_bytes || b.pixels.len() != expected_bytes {
        return Err(DesignError::InvalidParams(format!(
            "invalid RGBA buffer lengths: expected {expected_bytes}, got {} and {}",
            a.pixels.len(),
            b.pixels.len()
        )));
    }

    let _src_a_res = if a_precharged && a.budget_guard.reserved_bytes() >= expected_bytes {
        None
    } else {
        Some(budget.try_reserve(expected_bytes)?)
    };
    let _src_b_res = if b_precharged && b.budget_guard.reserved_bytes() >= expected_bytes {
        None
    } else {
        Some(budget.try_reserve(expected_bytes)?)
    };
    let _diff_out_res = if opts.include_diff_image {
        Some(budget.try_reserve(expected_bytes)?)
    } else {
        None
    };
    let mut diff_pixels = if opts.include_diff_image {
        vec![0_u8; expected_bytes]
    } else {
        Vec::new()
    };

    let exact_mode = opts.threshold == 0.0 && !opts.ignore_aa;
    let max_delta = 35215.0_f64 * f64::from(opts.threshold) * f64::from(opts.threshold);
    let mut changed_pixels = 0_u64;
    let mut bounds: Option<DiffBounds> = None;

    for y in 0..h {
        let row_offset = (y as usize) * (w as usize) * 4;
        for x in 0..w {
            let pos = row_offset + (x as usize) * 4;
            let pa = &a.pixels[pos..pos + 4];
            let pb = &b.pixels[pos..pos + 4];

            if pa == pb {
                if opts.include_diff_image {
                    write_dimmed_gray(&mut diff_pixels[pos..pos + 4], pa);
                }
                continue;
            }

            let is_diff = if exact_mode {
                true
            } else {
                let delta = yiq_delta_at(&a.pixels, &b.pixels, pos, pos, false);
                delta.abs() > max_delta
            };

            if is_diff {
                if !exact_mode
                    && opts.ignore_aa
                    && (is_antialiased(&a.pixels, x, y, w, h, &b.pixels)
                        || is_antialiased(&b.pixels, x, y, w, h, &a.pixels))
                {
                    if opts.include_diff_image {
                        diff_pixels[pos] = 255;
                        diff_pixels[pos + 1] = 191;
                        diff_pixels[pos + 2] = 0;
                        diff_pixels[pos + 3] = 255;
                    }
                } else {
                    changed_pixels += 1;
                    bounds = Some(match bounds {
                        None => DiffBounds {
                            min_x: x,
                            min_y: y,
                            max_x: x,
                            max_y: y,
                        },
                        Some(prev) => DiffBounds {
                            min_x: prev.min_x.min(x),
                            min_y: prev.min_y.min(y),
                            max_x: prev.max_x.max(x),
                            max_y: prev.max_y.max(y),
                        },
                    });
                    if opts.include_diff_image {
                        diff_pixels[pos] = 255;
                        diff_pixels[pos + 1] = 0;
                        diff_pixels[pos + 2] = 0;
                        diff_pixels[pos + 3] = 255;
                    }
                }
            } else if opts.include_diff_image {
                write_dimmed_gray(&mut diff_pixels[pos..pos + 4], pa);
            }
        }
    }

    let ssim = if a.pixels == b.pixels {
        1.0
    } else {
        compute_ssim_integral_11x11(a, b, budget)?
    };

    let (diff_png, diff_png_res) = if opts.include_diff_image {
        let diff_img = RgbaImage {
            width: w,
            height: h,
            pixels: diff_pixels,
            budget_guard: ReservationHandle::default(),
        };
        let (bytes, res) =
            encode_rgba_png_reported(&diff_img, budget, PngCompression::Compact, &mut Vec::new())?;
        (Some(bytes), Some(res))
    } else {
        (None, None)
    };

    let diff_pct = if total_pixels == 0 {
        0.0
    } else {
        (changed_pixels as f64 / total_pixels as f64) * 100.0
    };

    let mut report = PixelDiffReport {
        width: w,
        height: h,
        total_pixels,
        changed_pixels,
        diff_pct,
        ssim,
        diff_png,
        budget_guard: ReservationHandle::default(),
    };
    if let Some(res) = diff_png_res {
        report.budget_guard.push(res);
    }
    report.normalize();
    Ok((report, bounds))
}

fn write_dimmed_gray(out: &mut [u8], px: &[u8]) {
    let a = f64::from(px[3]) / 255.0;
    let r = 255.0 + (f64::from(px[0]) - 255.0) * a;
    let g = 255.0 + (f64::from(px[1]) - 255.0) * a;
    let b = 255.0 + (f64::from(px[2]) - 255.0) * a;
    let luma = r * 0.29889531 + g * 0.58662247 + b * 0.11448223;
    let dimmed = (luma * 0.35).round().clamp(0.0, 255.0) as u8;
    out[0] = dimmed;
    out[1] = dimmed;
    out[2] = dimmed;
    out[3] = 255;
}

// Exact int32 numerator avoids float drift between opaque white and fully transparent pixels.
fn blend_white_num(channel: u8, alpha: u8) -> i32 {
    (255 - i32::from(alpha)) * 255 + i32::from(channel) * i32::from(alpha)
}

fn yiq_delta_at(img1: &[u8], img2: &[u8], k1: usize, k2: usize, y_only: bool) -> f64 {
    let a1 = img1[k1 + 3];
    let a2 = img2[k2 + 3];
    if img1[k1] == img2[k2]
        && img1[k1 + 1] == img2[k2 + 1]
        && img1[k1 + 2] == img2[k2 + 2]
        && a1 == a2
    {
        return 0.0;
    }

    let (dr, dg, db) = if a1 == 255 && a2 == 255 {
        (
            f64::from(img1[k1]) - f64::from(img2[k2]),
            f64::from(img1[k1 + 1]) - f64::from(img2[k2 + 1]),
            f64::from(img1[k1 + 2]) - f64::from(img2[k2 + 2]),
        )
    } else {
        (
            f64::from(blend_white_num(img1[k1], a1) - blend_white_num(img2[k2], a2)) / 255.0,
            f64::from(blend_white_num(img1[k1 + 1], a1) - blend_white_num(img2[k2 + 1], a2))
                / 255.0,
            f64::from(blend_white_num(img1[k1 + 2], a1) - blend_white_num(img2[k2 + 2], a2))
                / 255.0,
        )
    };

    let y = (dr * LUMA_R + dg * LUMA_G) + db * LUMA_B;
    if y_only {
        return y;
    }
    let i = (dr * 0.59597799 - dg * 0.27417610) - db * 0.32180189;
    let mut acc = (i * i) * 0.299;
    let q = (dr * 0.21147017 - dg * 0.52261711) + db * 0.31114694;
    acc += (q * q) * 0.1957;
    acc += (y * y) * 0.5053;
    if y > 0.0 { -acc } else { acc }
}

fn is_antialiased(img: &[u8], x1: u32, y1: u32, width: u32, height: u32, img2: &[u8]) -> bool {
    let x0 = x1.saturating_sub(1);
    let y0 = y1.saturating_sub(1);
    let x2 = (x1 + 1).min(width - 1);
    let y2 = (y1 + 1).min(height - 1);
    let pos = ((y1 as usize) * (width as usize) + (x1 as usize)) * 4;
    let mut zeroes = usize::from(x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2);
    let mut min = 0.0_f64;
    let mut max = 0.0_f64;
    let mut min_x = 0_u32;
    let mut min_y = 0_u32;
    let mut max_x = 0_u32;
    let mut max_y = 0_u32;

    for x in x0..=x2 {
        for y in y0..=y2 {
            if x == x1 && y == y1 {
                continue;
            }
            let pos2 = ((y as usize) * (width as usize) + (x as usize)) * 4;
            let delta = yiq_delta_at(img, img, pos, pos2, true);
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if delta < min {
                min = delta;
                min_x = x;
                min_y = y;
            } else if delta > max {
                max = delta;
                max_x = x;
                max_y = y;
            }
        }
    }

    if min == 0.0 || max == 0.0 {
        return false;
    }

    (has_many_siblings(img, min_x, min_y, width, height)
        && has_many_siblings(img2, min_x, min_y, width, height))
        || (has_many_siblings(img, max_x, max_y, width, height)
            && has_many_siblings(img2, max_x, max_y, width, height))
}

fn has_many_siblings(img: &[u8], x1: u32, y1: u32, width: u32, height: u32) -> bool {
    let x0 = x1.saturating_sub(1);
    let y0 = y1.saturating_sub(1);
    let x2 = (x1 + 1).min(width - 1);
    let y2 = (y1 + 1).min(height - 1);
    let pos = ((y1 as usize) * (width as usize) + (x1 as usize)) * 4;
    let mut zeroes = usize::from(x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2);
    let target = &img[pos..pos + 4];

    for x in x0..=x2 {
        for y in y0..=y2 {
            if x == x1 && y == y1 {
                continue;
            }
            let pos2 = ((y as usize) * (width as usize) + (x as usize)) * 4;
            if &img[pos2..pos2 + 4] == target {
                zeroes += 1;
                if zeroes > 2 {
                    return true;
                }
            }
        }
    }
    false
}

fn pixel_luminance(px: &[u8]) -> f64 {
    let a = px[3];
    if a == 255 {
        return (f64::from(px[0]) * LUMA_R + f64::from(px[1]) * LUMA_G) + f64::from(px[2]) * LUMA_B;
    }
    let r = f64::from(blend_white_num(px[0], a)) / 255.0;
    let g = f64::from(blend_white_num(px[1], a)) / 255.0;
    let b = f64::from(blend_white_num(px[2], a)) / 255.0;
    (r * LUMA_R + g * LUMA_G) + b * LUMA_B
}

fn compute_ssim_integral_11x11(
    a: &RgbaImage,
    b: &RgbaImage,
    budget: &RequestMemoryBudget,
) -> DesignResult<f64> {
    const RING_ROWS: usize = 13;
    const STRIP_OUT_MAX: usize = 64;
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);

    let w = a.width as usize;
    let h = a.height as usize;
    let mut win = 11_usize.min(h).min(w);
    if (win & 1) == 0 {
        win = win.saturating_sub(1).max(1);
    }
    let oh_total = h - win + 1;
    let ow = w - win + 1;
    let strip_out = STRIP_OUT_MAX.min(oh_total);
    let row_bytes = w * 4;
    let mut total_sum = 0.0_f64;

    if win == 1 {
        for y0 in (0..oh_total).step_by(strip_out) {
            let oh = strip_out.min(oh_total - y0);
            let strip_start = y0 * row_bytes;
            let strip_end = (y0 + oh) * row_bytes;
            if a.pixels[strip_start..strip_end] == b.pixels[strip_start..strip_end] {
                total_sum += (oh * ow) as f64;
                continue;
            }
            let mut strip_any_luma_diff = false;
            let mut strip_sum = 0.0_f64;
            for local_row in 0..oh {
                let px_row_offset = (y0 + local_row) * row_bytes;
                for x in 0..w {
                    let pos = px_row_offset + x * 4;
                    let la = pixel_luminance(&a.pixels[pos..pos + 4]);
                    let lb = pixel_luminance(&b.pixels[pos..pos + 4]);
                    if la != lb {
                        strip_any_luma_diff = true;
                    }
                    let num = ((la * lb) * 2.0 + C1) * C2;
                    let den = ((la * la + lb * lb) + C1) * C2;
                    strip_sum += if den > 0.0 { num / den } else { 1.0 };
                }
            }
            total_sum += if strip_any_luma_diff {
                strip_sum
            } else {
                (oh * ow) as f64
            };
        }
        return Ok((total_sum / ((oh_total * ow) as f64)).clamp(-1.0, 1.0));
    }

    let inv_n = 1.0 / ((win * win) as f64);
    let stride = w + 1;
    let sat_bytes = RING_ROWS
        .checked_mul(stride)
        .and_then(|n| n.checked_mul(5 * std::mem::size_of::<f64>()))
        .unwrap_or(usize::MAX);
    let _sat_res = budget.try_reserve(sat_bytes)?;

    // Resetting the 13-row SAT ring every 64 output rows matches compare.py bitwise in O(W) memory.
    let mut ring = vec![[0.0_f64; 5]; RING_ROWS * stride];

    for y0 in (0..oh_total).step_by(strip_out) {
        let oh = strip_out.min(oh_total - y0);
        let sh = oh + win - 1;
        let strip_start = y0 * row_bytes;
        let strip_end = (y0 + sh) * row_bytes;
        if a.pixels[strip_start..strip_end] == b.pixels[strip_start..strip_end] {
            total_sum += (oh * ow) as f64;
            continue;
        }

        ring[..stride].fill([0.0; 5]);
        let mut strip_any_luma_diff = false;
        let mut strip_sum = 0.0_f64;

        for local_row in 0..sh {
            let r = local_row + 1;
            let cur_row = (r % RING_ROWS) * stride;
            let prev_row = ((r - 1) % RING_ROWS) * stride;
            ring[cur_row] = [0.0; 5];
            let mut prefix = [0.0_f64; 5];
            let px_row_offset = (y0 + local_row) * row_bytes;
            for x in 0..w {
                let pos = px_row_offset + x * 4;
                let la = pixel_luminance(&a.pixels[pos..pos + 4]);
                let lb = pixel_luminance(&b.pixels[pos..pos + 4]);
                if la != lb {
                    strip_any_luma_diff = true;
                }
                prefix[0] += la;
                prefix[1] += lb;
                prefix[2] += la * la;
                prefix[3] += lb * lb;
                prefix[4] += la * lb;
                let above = ring[prev_row + x + 1];
                ring[cur_row + x + 1] = [
                    above[0] + prefix[0],
                    above[1] + prefix[1],
                    above[2] + prefix[2],
                    above[3] + prefix[3],
                    above[4] + prefix[4],
                ];
            }

            if r >= win {
                let row0 = ((r - win) % RING_ROWS) * stride;
                let row1 = cur_row;
                for x0 in 0..ow {
                    let x1 = x0 + win;
                    let s11 = ring[row1 + x1];
                    let s01 = ring[row0 + x1];
                    let s10 = ring[row1 + x0];
                    let s00 = ring[row0 + x0];

                    let m1 = (((s11[0] - s01[0]) - s10[0]) + s00[0]) * inv_n;
                    let m2 = (((s11[1] - s01[1]) - s10[1]) + s00[1]) * inv_n;
                    let mut v1 = (((s11[2] - s01[2]) - s10[2]) + s00[2]) * inv_n;
                    let mut v2 = (((s11[3] - s01[3]) - s10[3]) + s00[3]) * inv_n;
                    let mut c12 = (((s11[4] - s01[4]) - s10[4]) + s00[4]) * inv_n;

                    let mut m12 = m1 * m2;
                    c12 -= m12;
                    let mut m1_sq = m1 * m1;
                    let m2_sq = m2 * m2;
                    v1 = (v1 - m1_sq).max(0.0);
                    v2 = (v2 - m2_sq).max(0.0);

                    m12 = m12 * 2.0 + C1;
                    c12 = c12 * 2.0 + C2;
                    m12 *= c12;

                    m1_sq = (m1_sq + m2_sq) + C1;
                    v1 = (v1 + v2) + C2;
                    m1_sq *= v1;

                    strip_sum += if m1_sq > 0.0 { m12 / m1_sq } else { 1.0 };
                }
            }
        }

        total_sum += if strip_any_luma_diff {
            strip_sum
        } else {
            (oh * ow) as f64
        };
    }

    Ok((total_sum / ((oh_total * ow) as f64)).clamp(-1.0, 1.0))
}
