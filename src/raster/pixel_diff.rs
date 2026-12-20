use crate::error::{DesignError, DesignResult};
use crate::ir::{DiffOptions, PixelDiffReport, RgbaImage};
use crate::raster::{RequestMemoryBudget, encode_rgba_png_deterministic_budgeted};
use crate::traits::PixelComparator;

#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultPixelComparator;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffBounds {
    pub min_x: u32,
    pub min_y: u32,
    pub max_x: u32,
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

pub fn diff_rgba_with_budget(
    a: &RgbaImage,
    b: &RgbaImage,
    opts: DiffOptions,
    budget: &RequestMemoryBudget,
) -> DesignResult<PixelDiffReport> {
    let (report, _) = diff_rgba_with_bounds(a, b, opts, budget)?;
    Ok(report)
}

pub fn diff_rgba_with_bounds(
    a: &RgbaImage,
    b: &RgbaImage,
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
    let total_pixels = u64::from(w) * u64::from(h);
    let expected_bytes = usize::try_from(total_pixels)
        .ok()
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| {
            DesignError::InvalidParams("image byte length overflows usize".to_owned())
        })?;
    if a.pixels.len() != expected_bytes || b.pixels.len() != expected_bytes {
        return Err(DesignError::InvalidParams(format!(
            "invalid RGBA buffer lengths: expected {expected_bytes}, got {} and {}",
            a.pixels.len(),
            b.pixels.len()
        )));
    }

    let _src_a_res = budget.try_reserve(expected_bytes)?;
    let _src_b_res = budget.try_reserve(expected_bytes)?;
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
                let delta = yiq_delta_at(&a.pixels, &b.pixels, pos, pos, x, y, x, y, false);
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

    let (diff_png, _diff_png_res) = if opts.include_diff_image {
        let diff_img = RgbaImage {
            width: w,
            height: h,
            pixels: diff_pixels,
            budget_guard: crate::limits::ReservationHandle::default(),
        };
        let (bytes, res) = encode_rgba_png_deterministic_budgeted(&diff_img, budget)?;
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
        budget_guard: crate::limits::ReservationHandle::default(),
    };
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

fn blend_on_bg(channel: u8, alpha: u8, bg: f64) -> f64 {
    let a = f64::from(alpha) / 255.0;
    bg + (f64::from(channel) - bg) * a
}

#[allow(clippy::too_many_arguments)]
fn yiq_delta_at(
    img1: &[u8],
    img2: &[u8],
    k1: usize,
    k2: usize,
    x1: u32,
    y1: u32,
    x2: u32,
    y2: u32,
    y_only: bool,
) -> f64 {
    let a1 = img1[k1 + 3];
    let a2 = img2[k2 + 3];
    if img1[k1] == img2[k2]
        && img1[k1 + 1] == img2[k2 + 1]
        && img1[k1 + 2] == img2[k2 + 2]
        && a1 == a2
    {
        return 0.0;
    }

    let bg1 = if (x1.wrapping_add(y1)) & 1 == 0 {
        255.0
    } else {
        192.0
    };
    let bg2 = if (x2.wrapping_add(y2)) & 1 == 0 {
        255.0
    } else {
        192.0
    };

    let (r1, g1, b1) = if a1 < 255 {
        (
            blend_on_bg(img1[k1], a1, bg1),
            blend_on_bg(img1[k1 + 1], a1, bg1),
            blend_on_bg(img1[k1 + 2], a1, bg1),
        )
    } else {
        (
            f64::from(img1[k1]),
            f64::from(img1[k1 + 1]),
            f64::from(img1[k1 + 2]),
        )
    };
    let (r2, g2, b2) = if a2 < 255 {
        (
            blend_on_bg(img2[k2], a2, bg2),
            blend_on_bg(img2[k2 + 1], a2, bg2),
            blend_on_bg(img2[k2 + 2], a2, bg2),
        )
    } else {
        (
            f64::from(img2[k2]),
            f64::from(img2[k2 + 1]),
            f64::from(img2[k2 + 2]),
        )
    };

    let dr = r1 - r2;
    let dg = g1 - g2;
    let db = b1 - b2;
    let y = dr * 0.29889531 + dg * 0.58662247 + db * 0.11448223;
    if y_only {
        return y;
    }
    let i = dr * 0.59597799 - dg * 0.27417610 - db * 0.32180189;
    let q = dr * 0.21147017 - dg * 0.52261711 + db * 0.31114694;
    let delta = 0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q;
    if y > 0.0 { -delta } else { delta }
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
            let delta = yiq_delta_at(img, img, pos, pos2, x1, y1, x, y, true);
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

fn pixel_luminance(px: &[u8], x: usize, y: usize) -> f64 {
    let a = px[3];
    if a == 255 {
        return f64::from(px[0]) * 0.299 + f64::from(px[1]) * 0.587 + f64::from(px[2]) * 0.114;
    }
    let bg = if (x + y) & 1 == 0 { 255.0 } else { 192.0 };
    let r = blend_on_bg(px[0], a, bg);
    let g = blend_on_bg(px[1], a, bg);
    let b = blend_on_bg(px[2], a, bg);
    r * 0.299 + g * 0.587 + b * 0.114
}

fn compute_ssim_integral_11x11(
    a: &RgbaImage,
    b: &RgbaImage,
    budget: &RequestMemoryBudget,
) -> DesignResult<f64> {
    const HALF: usize = 5;
    const RING_ROWS: usize = 13;
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);

    let w = a.width as usize;
    let h = a.height as usize;
    let stride = w + 1;
    let sat_bytes = RING_ROWS
        .checked_mul(stride)
        .and_then(|n| n.checked_mul(5 * std::mem::size_of::<f64>()))
        .unwrap_or(usize::MAX);
    let _sat_res = budget.try_reserve(sat_bytes)?;

    // Rolling 13-row 2D summed-area table keeps O(W*H) time and O(W) memory within request budget.
    let mut ring = vec![[0.0_f64; 5]; RING_ROWS * stride];
    let mut ssim_sum = 0.0_f64;
    let mut next_eval_y = 0_usize;

    let eval_row = |y: usize, ring: &[[f64; 5]]| -> f64 {
        let y0 = y.saturating_sub(HALF);
        let y1 = (y + HALF).min(h - 1) + 1;
        let row0 = (y0 % RING_ROWS) * stride;
        let row1 = (y1 % RING_ROWS) * stride;
        let win_h = (y1 - y0) as f64;
        let mut row_ssim = 0.0_f64;
        for x in 0..w {
            let x0 = x.saturating_sub(HALF);
            let x1 = (x + HALF).min(w - 1) + 1;
            let count = win_h * ((x1 - x0) as f64);
            let inv_n = 1.0 / count;
            let s11 = ring[row1 + x1];
            let s01 = ring[row0 + x1];
            let s10 = ring[row1 + x0];
            let s00 = ring[row0 + x0];

            let sum_a = s11[0] - s01[0] - s10[0] + s00[0];
            let sum_b = s11[1] - s01[1] - s10[1] + s00[1];
            let sum_a2 = s11[2] - s01[2] - s10[2] + s00[2];
            let sum_b2 = s11[3] - s01[3] - s10[3] + s00[3];
            let sum_ab = s11[4] - s01[4] - s10[4] + s00[4];

            let mu_a = sum_a * inv_n;
            let mu_b = sum_b * inv_n;
            let var_a = (sum_a2 * inv_n - mu_a * mu_a).max(0.0);
            let var_b = (sum_b2 * inv_n - mu_b * mu_b).max(0.0);
            let cov_ab = sum_ab * inv_n - mu_a * mu_b;

            let num = (2.0 * mu_a * mu_b + C1) * (2.0 * cov_ab + C2);
            let den = (mu_a * mu_a + mu_b * mu_b + C1) * (var_a + var_b + C2);
            row_ssim += if den > 0.0 { num / den } else { 1.0 };
        }
        row_ssim
    };

    for row_in in 0..h {
        let r = row_in + 1;
        let cur_row = (r % RING_ROWS) * stride;
        let prev_row = ((r - 1) % RING_ROWS) * stride;
        ring[cur_row] = [0.0; 5];
        let mut prefix = [0.0_f64; 5];
        let px_row_offset = row_in * w * 4;
        for x in 0..w {
            let pos = px_row_offset + x * 4;
            let la = pixel_luminance(&a.pixels[pos..pos + 4], x, row_in);
            let lb = pixel_luminance(&b.pixels[pos..pos + 4], x, row_in);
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

        while next_eval_y < h && (next_eval_y + HALF).min(h - 1) < r {
            ssim_sum += eval_row(next_eval_y, &ring);
            next_eval_y += 1;
        }
    }

    Ok((ssim_sum / ((w * h) as f64)).clamp(-1.0, 1.0))
}
