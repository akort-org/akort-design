use std::collections::VecDeque;

use tiny_skia::{ColorU8, Mask, Pixmap, PremultipliedColorU8};

use crate::error::DesignResult;
use crate::ir::{BlendMode, ImageFilters};
use crate::raster::{MemoryReservation, RequestMemoryBudget, alloc_budgeted_pixmap};

pub fn composite_custom_blend(
    dst: &mut Pixmap,
    src: &Pixmap,
    offset_x: i32,
    offset_y: i32,
    opacity: f32,
    mode: BlendMode,
    mask: Option<&Mask>,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let dst_w = dst.width() as i32;
    let dst_h = dst.height() as i32;
    let src_w = src.width() as i32;
    let src_h = src.height() as i32;

    let x_start = offset_x.max(0);
    let y_start = offset_y.max(0);
    let x_end = offset_x.saturating_add(src_w).min(dst_w);
    let y_end = offset_y.saturating_add(src_h).min(dst_h);
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    let mask_data = mask.and_then(|m| {
        if m.width() == dst.width() && m.height() == dst.height() {
            Some(m.data())
        } else {
            None
        }
    });
    let dst_stride = dst.width() as usize;
    let src_stride = src.width() as usize;
    let src_pixels = src.pixels();
    let dst_pixels = dst.pixels_mut();

    for dy in y_start..y_end {
        let sy = (dy - offset_y) as usize;
        let dst_row = dy as usize * dst_stride;
        let src_row = sy * src_stride;
        for dx in x_start..x_end {
            let sx = (dx - offset_x) as usize;
            let sp = src_pixels[src_row + sx];
            if sp.alpha() == 0 {
                continue;
            }
            let dst_idx = dst_row + dx as usize;
            let mask_factor = mask_data.map_or(1.0_f32, |m| f32::from(m[dst_idx]) / 255.0);
            let scale = opacity * mask_factor;
            if scale <= 0.0 {
                continue;
            }

            let sd = sp.demultiply();
            let sr = f32::from(sd.red()) / 255.0;
            let sg = f32::from(sd.green()) / 255.0;
            let sb = f32::from(sd.blue()) / 255.0;
            let sa = (f32::from(sd.alpha()) / 255.0) * scale;

            let dp = dst_pixels[dst_idx];
            let dd = dp.demultiply();
            let dr = f32::from(dd.red()) / 255.0;
            let dg = f32::from(dd.green()) / 255.0;
            let db = f32::from(dd.blue()) / 255.0;
            let da = f32::from(dd.alpha()) / 255.0;

            let blend = |d: f32, s: f32| -> f32 {
                match mode {
                    BlendMode::LinearBurn => (d + s - 1.0).clamp(0.0, 1.0),
                    BlendMode::LinearDodge => (d + s).min(1.0),
                    _ => s,
                }
            };

            let out_a = (sa + da * (1.0 - sa)).clamp(0.0, 1.0);
            if out_a <= 0.0 {
                dst_pixels[dst_idx] = PremultipliedColorU8::TRANSPARENT;
                continue;
            }

            let mix = |d: f32, s: f32| -> f32 {
                ((1.0 - da) * sa * s + (1.0 - sa) * da * d + sa * da * blend(d, s))
                    .clamp(0.0, out_a)
            };
            let out_a_u8 = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            let to_pm =
                |c: f32| -> u8 { ((c * 255.0).round().clamp(0.0, f32::from(out_a_u8))) as u8 };
            let pr = to_pm(mix(dr, sr));
            let pg = to_pm(mix(dg, sg));
            let pb = to_pm(mix(db, sb));
            dst_pixels[dst_idx] = PremultipliedColorU8::from_rgba(pr, pg, pb, out_a_u8)
                .unwrap_or(PremultipliedColorU8::TRANSPARENT);
        }
    }
}

fn build_gaussian_kernel(sigma: f32) -> Vec<f32> {
    if !sigma.is_finite() || sigma <= 0.05 {
        return vec![1.0];
    }
    let radius = (sigma * 3.0).ceil().min(256.0) as usize;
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
    if !sigma.is_finite() || sigma <= 0.05 {
        return Ok(());
    }
    let kernel = build_gaussian_kernel(sigma);
    let radius = (kernel.len() / 2) as isize;
    if radius == 0 {
        return Ok(());
    }
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    let byte_len = w
        .checked_mul(h)
        .and_then(|p| p.checked_mul(4))
        .unwrap_or(usize::MAX);
    let _res = budget.try_reserve(byte_len)?;
    let mut tmp = vec![0_u8; byte_len];
    let src = pixmap.data();

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0_f32; 4];
            for (ki, &weight) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - radius).clamp(0, w as isize - 1) as usize;
                let idx = (row + sx) * 4;
                acc[0] += f32::from(src[idx]) * weight;
                acc[1] += f32::from(src[idx + 1]) * weight;
                acc[2] += f32::from(src[idx + 2]) * weight;
                acc[3] += f32::from(src[idx + 3]) * weight;
            }
            let out_idx = (row + x) * 4;
            let a = acc[3].round().clamp(0.0, 255.0) as u8;
            tmp[out_idx] = acc[0].round().clamp(0.0, f32::from(a)) as u8;
            tmp[out_idx + 1] = acc[1].round().clamp(0.0, f32::from(a)) as u8;
            tmp[out_idx + 2] = acc[2].round().clamp(0.0, f32::from(a)) as u8;
            tmp[out_idx + 3] = a;
        }
    }

    let dst = pixmap.data_mut();
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0_f32; 4];
            for (ki, &weight) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - radius).clamp(0, h as isize - 1) as usize;
                let idx = (sy * w + x) * 4;
                acc[0] += f32::from(tmp[idx]) * weight;
                acc[1] += f32::from(tmp[idx + 1]) * weight;
                acc[2] += f32::from(tmp[idx + 2]) * weight;
                acc[3] += f32::from(tmp[idx + 3]) * weight;
            }
            let out_idx = (row + x) * 4;
            let a = acc[3].round().clamp(0.0, 255.0) as u8;
            dst[out_idx] = acc[0].round().clamp(0.0, f32::from(a)) as u8;
            dst[out_idx + 1] = acc[1].round().clamp(0.0, f32::from(a)) as u8;
            dst[out_idx + 2] = acc[2].round().clamp(0.0, f32::from(a)) as u8;
            dst[out_idx + 3] = a;
        }
    }
    Ok(())
}

pub fn gaussian_blur_alpha(
    alpha: &mut [u8],
    width: u32,
    height: u32,
    sigma: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    if !sigma.is_finite() || sigma <= 0.05 {
        return Ok(());
    }
    let kernel = build_gaussian_kernel(sigma);
    let radius = (kernel.len() / 2) as isize;
    if radius == 0 {
        return Ok(());
    }
    let w = width as usize;
    let h = height as usize;
    let len = w.saturating_mul(h);
    if alpha.len() < len {
        return Ok(());
    }
    let _res = budget.try_reserve(len)?;
    let mut tmp = vec![0_u8; len];

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0_f32;
            for (ki, &weight) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - radius).clamp(0, w as isize - 1) as usize;
                acc += f32::from(alpha[row + sx]) * weight;
            }
            tmp[row + x] = acc.round().clamp(0.0, 255.0) as u8;
        }
    }
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0_f32;
            for (ki, &weight) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - radius).clamp(0, h as isize - 1) as usize;
                acc += f32::from(tmp[sy * w + x]) * weight;
            }
            alpha[row + x] = acc.round().clamp(0.0, 255.0) as u8;
        }
    }
    Ok(())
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

pub(super) fn image_filters_are_identity(filters: ImageFilters) -> bool {
    filters.exposure == 0.0
        && filters.contrast == 0.0
        && filters.saturation == 0.0
        && filters.temperature == 0.0
        && filters.tint == 0.0
        && filters.highlights == 0.0
        && filters.shadows == 0.0
}

pub fn apply_image_filters(
    src: &Pixmap,
    filters: ImageFilters,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Pixmap, MemoryReservation)> {
    let (mut out, res) = alloc_budgeted_pixmap(budget, src.width(), src.height())?;
    let exposure_mul = 2.0_f32.powf(filters.exposure.clamp(-4.0, 4.0));
    let contrast_mul = (1.0 + filters.contrast.clamp(-1.0, 1.0)).max(0.0);
    let sat_mul = (1.0 + filters.saturation.clamp(-1.0, 1.0)).max(0.0);
    let temp = filters.temperature.clamp(-1.0, 1.0) * 0.15;
    let tint = filters.tint.clamp(-1.0, 1.0) * 0.15;
    let highlights = filters.highlights.clamp(-1.0, 1.0) * 0.25;
    let shadows = filters.shadows.clamp(-1.0, 1.0) * 0.25;

    for (dst_px, src_px) in out.pixels_mut().iter_mut().zip(src.pixels().iter()) {
        if src_px.alpha() == 0 {
            *dst_px = PremultipliedColorU8::TRANSPARENT;
            continue;
        }
        let d = src_px.demultiply();
        let mut r = f32::from(d.red()) / 255.0;
        let mut g = f32::from(d.green()) / 255.0;
        let mut b = f32::from(d.blue()) / 255.0;

        r *= exposure_mul;
        g *= exposure_mul;
        b *= exposure_mul;

        r = (r - 0.5) * contrast_mul + 0.5;
        g = (g - 0.5) * contrast_mul + 0.5;
        b = (b - 0.5) * contrast_mul + 0.5;

        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        r = luma + (r - luma) * sat_mul;
        g = luma + (g - luma) * sat_mul;
        b = luma + (b - luma) * sat_mul;

        r += temp;
        b -= temp;
        g += tint;

        if luma > 0.5 {
            let w = (luma - 0.5) * 2.0;
            r += highlights * w;
            g += highlights * w;
            b += highlights * w;
        } else {
            let w = (0.5 - luma) * 2.0;
            r += shadows * w;
            g += shadows * w;
            b += shadows * w;
        }

        let nr = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
        let ng = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
        let nb = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
        *dst_px = ColorU8::from_rgba(nr, ng, nb, d.alpha()).premultiply();
    }
    Ok((out, res))
}
