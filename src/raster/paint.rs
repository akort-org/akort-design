use std::collections::VecDeque;
use std::f32::consts::TAU;

use tiny_skia::{
    BlendMode as SkiaBlendMode, Color, ColorU8, FillRule, FilterQuality,
    GradientStop as SkiaGradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint as SkiaPaint,
    Path, PathBuilder, PathSegment, Pixmap, PixmapPaint, Point, PremultipliedColorU8,
    RadialGradient, Rect, Shader, SpreadMode, Stroke as SkiaStroke, StrokeDash, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, CapabilityDiagnostic, ColorRgba, CornerRadii, GradientStop, ImageFilters,
    ImageScaleMode, NodeKind, NodeRecord, Paint, PaintKind, Stroke, StrokeAlign, StrokeCap,
    StrokeJoin, StrokeWeights, Transform2D,
};
use crate::raster::{
    MemoryReservation, RequestMemoryBudget, alloc_budgeted_mask, alloc_budgeted_pixmap,
    transform2d_to_skia,
};

pub fn is_custom_blend_mode(mode: BlendMode) -> bool {
    matches!(mode, BlendMode::LinearBurn | BlendMode::LinearDodge)
}

pub fn map_blend_mode(mode: BlendMode) -> SkiaBlendMode {
    match mode {
        BlendMode::PassThrough | BlendMode::Normal => SkiaBlendMode::SourceOver,
        BlendMode::Darken => SkiaBlendMode::Darken,
        BlendMode::Multiply => SkiaBlendMode::Multiply,
        BlendMode::LinearBurn => SkiaBlendMode::Multiply,
        BlendMode::ColorBurn => SkiaBlendMode::ColorBurn,
        BlendMode::Lighten => SkiaBlendMode::Lighten,
        BlendMode::Screen => SkiaBlendMode::Screen,
        BlendMode::LinearDodge => SkiaBlendMode::Plus,
        BlendMode::ColorDodge => SkiaBlendMode::ColorDodge,
        BlendMode::Overlay => SkiaBlendMode::Overlay,
        BlendMode::SoftLight => SkiaBlendMode::SoftLight,
        BlendMode::HardLight => SkiaBlendMode::HardLight,
        BlendMode::Difference => SkiaBlendMode::Difference,
        BlendMode::Exclusion => SkiaBlendMode::Exclusion,
        BlendMode::Hue => SkiaBlendMode::Hue,
        BlendMode::Saturation => SkiaBlendMode::Saturation,
        BlendMode::Color => SkiaBlendMode::Color,
        BlendMode::Luminosity => SkiaBlendMode::Luminosity,
    }
}

pub fn color_to_skia(color: ColorRgba, opacity: f32) -> Color {
    let r = color.r.clamp(0.0, 1.0);
    let g = color.g.clamp(0.0, 1.0);
    let b = color.b.clamp(0.0, 1.0);
    let a = (color.a * opacity).clamp(0.0, 1.0);
    Color::from_rgba(r, g, b, a).unwrap_or(Color::TRANSPARENT)
}

pub fn color_to_premul_u8(color: ColorRgba, opacity: f32) -> PremultipliedColorU8 {
    let r = (color.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = ((color.a * opacity).clamp(0.0, 1.0) * 255.0).round() as u8;
    ColorU8::from_rgba(r, g, b, a).premultiply()
}

pub fn sort_gradient_stops(stops: &[GradientStop]) -> Vec<(f32, ColorRgba)> {
    let mut sorted: Vec<(f32, ColorRgba)> = stops
        .iter()
        .map(|s| (s.position.clamp(0.0, 1.0), s.color))
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    sorted
}

pub fn sample_sorted_gradient_stops(
    sorted: &[(f32, ColorRgba)],
    t: f32,
    opacity: f32,
) -> ColorRgba {
    if sorted.is_empty() {
        return ColorRgba::new(0.0, 0.0, 0.0, 0.0);
    }
    if sorted.len() == 1 {
        let mut c = sorted[0].1;
        c.a = (c.a * opacity).clamp(0.0, 1.0);
        return c;
    }
    let t = t.clamp(0.0, 1.0);

    if t <= sorted[0].0 {
        let mut c = sorted[0].1;
        c.a = (c.a * opacity).clamp(0.0, 1.0);
        return c;
    }
    if let Some(&(last_pos, last_col)) = sorted.last()
        && t >= last_pos
    {
        let mut c = last_col;
        c.a = (c.a * opacity).clamp(0.0, 1.0);
        return c;
    }

    for pair in sorted.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if t >= p0 && t <= p1 {
            let span = p1 - p0;
            let k = if span <= 1e-6 { 0.0 } else { (t - p0) / span };
            return ColorRgba::new(
                c0.r + (c1.r - c0.r) * k,
                c0.g + (c1.g - c0.g) * k,
                c0.b + (c1.b - c0.b) * k,
                ((c0.a + (c1.a - c0.a) * k) * opacity).clamp(0.0, 1.0),
            );
        }
    }

    let mut c = sorted[sorted.len() - 1].1;
    c.a = (c.a * opacity).clamp(0.0, 1.0);
    c
}

pub fn sample_gradient_stops(stops: &[GradientStop], t: f32, opacity: f32) -> ColorRgba {
    let sorted = sort_gradient_stops(stops);
    sample_sorted_gradient_stops(&sorted, t, opacity)
}

fn to_skia_stops(stops: &[GradientStop], opacity: f32) -> Vec<SkiaGradientStop> {
    let mut pairs: Vec<(f32, Color)> = stops
        .iter()
        .map(|s| (s.position.clamp(0.0, 1.0), color_to_skia(s.color, opacity)))
        .collect();
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    pairs
        .into_iter()
        .map(|(pos, color)| SkiaGradientStop::new(pos, color))
        .collect()
}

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

fn image_filters_are_identity(filters: ImageFilters) -> bool {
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

pub(crate) struct FillTarget<'a> {
    pub pixmap: &'a mut Pixmap,
    pub path: &'a Path,
    pub fill_rule: FillRule,
    pub transform: Transform,
    pub node_w: f32,
    pub node_h: f32,
    pub clip_mask: Option<&'a Mask>,
    pub budget: &'a RequestMemoryBudget,
}

fn transformed_path_clamped_rect(
    path: &Path,
    transform: Transform,
    canvas_w: u32,
    canvas_h: u32,
) -> Option<(i32, i32, u32, u32)> {
    let transformed = path.clone().transform(transform)?;
    let b = transformed.bounds();
    let min_x = (b.left().floor() as i32 - 1).max(0);
    let min_y = (b.top().floor() as i32 - 1).max(0);
    let max_x = (b.right().ceil() as i32 + 1).min(canvas_w as i32);
    let max_y = (b.bottom().ceil() as i32 + 1).min(canvas_h as i32);
    if min_x >= max_x || min_y >= max_y {
        return None;
    }
    Some((min_x, min_y, (max_x - min_x) as u32, (max_y - min_y) as u32))
}

fn build_linear_gradient_shader(
    stops: &[GradientStop],
    grad_ts: Transform2D,
    node_w: f32,
    node_h: f32,
    opacity: f32,
) -> Option<Shader<'static>> {
    let skia_stops = to_skia_stops(stops, opacity);
    if skia_stops.is_empty() {
        return None;
    }
    if skia_stops.len() == 1 {
        return Some(Shader::SolidColor(color_to_skia(stops[0].color, opacity)));
    }
    let uv_to_grad = transform2d_to_skia(grad_ts);
    let grad_to_uv = uv_to_grad.invert()?;
    let box_scale = Transform::from_scale(node_w.max(1e-4), node_h.max(1e-4));
    let grad_to_node = box_scale.pre_concat(grad_to_uv);
    LinearGradient::new(
        Point::from_xy(0.0, 0.5),
        Point::from_xy(1.0, 0.5),
        skia_stops,
        SpreadMode::Pad,
        grad_to_node,
    )
}

fn build_radial_gradient_shader(
    stops: &[GradientStop],
    grad_ts: Transform2D,
    node_w: f32,
    node_h: f32,
    opacity: f32,
) -> Option<Shader<'static>> {
    let skia_stops = to_skia_stops(stops, opacity);
    if skia_stops.is_empty() {
        return None;
    }
    if skia_stops.len() == 1 {
        return Some(Shader::SolidColor(color_to_skia(stops[0].color, opacity)));
    }
    let uv_to_grad = transform2d_to_skia(grad_ts);
    let grad_to_uv = uv_to_grad.invert()?;
    let box_scale = Transform::from_scale(node_w.max(1e-4), node_h.max(1e-4));
    let grad_to_node = box_scale.pre_concat(grad_to_uv);
    RadialGradient::new(
        Point::from_xy(0.5, 0.5),
        0.0,
        Point::from_xy(0.5, 0.5),
        0.5,
        skia_stops,
        SpreadMode::Pad,
        grad_to_node,
    )
}

fn smallest_singular_value(ts: Transform) -> f32 {
    let squares = ts.sx * ts.sx + ts.kx * ts.kx + ts.ky * ts.ky + ts.sy * ts.sy;
    let det = (ts.sx * ts.sy - ts.kx * ts.ky).abs();
    let spread = (squares * squares - 4.0 * det * det).max(0.0).sqrt();
    let longest = ((squares + spread) * 0.5).sqrt();
    if longest > 0.0 { det / longest } else { 0.0 }
}

#[allow(clippy::too_many_arguments)]
fn build_image_shader<'a>(
    img: &'a Pixmap,
    scale_mode: ImageScaleMode,
    image_transform: Option<Transform2D>,
    scaling_factor: f32,
    node_w: f32,
    node_h: f32,
    world_ts: Transform,
    opacity: f32,
) -> Shader<'a> {
    let iw = img.width().max(1) as f32;
    let ih = img.height().max(1) as f32;
    let nw = node_w.max(1e-4);
    let nh = node_h.max(1e-4);

    let (spread, ts) = match scale_mode {
        ImageScaleMode::Fill => {
            let s = (nw / iw).max(nh / ih);
            let tx = (nw - iw * s) * 0.5;
            let ty = (nh - ih * s) * 0.5;
            (SpreadMode::Pad, Transform::from_row(s, 0.0, 0.0, s, tx, ty))
        }
        ImageScaleMode::Fit => {
            let s = (nw / iw).min(nh / ih);
            let tx = (nw - iw * s) * 0.5;
            let ty = (nh - ih * s) * 0.5;
            (SpreadMode::Pad, Transform::from_row(s, 0.0, 0.0, s, tx, ty))
        }
        ImageScaleMode::Crop => {
            let base = if let Some(t) = image_transform {
                let uv_to_img = transform2d_to_skia(t);
                uv_to_img.invert().unwrap_or_else(Transform::identity)
            } else {
                Transform::identity()
            };
            let box_scale = Transform::from_scale(nw, nh);
            let inv_img = Transform::from_scale(1.0 / iw, 1.0 / ih);
            (
                SpreadMode::Pad,
                box_scale.pre_concat(base).pre_concat(inv_img),
            )
        }
        ImageScaleMode::Tile => {
            let s = if scaling_factor.is_finite() && scaling_factor > 0.0 {
                scaling_factor
            } else {
                1.0
            };
            (SpreadMode::Repeat, Transform::from_scale(s, s))
        }
    };

    let quality = if smallest_singular_value(world_ts.pre_concat(ts)) > 1.000_001 {
        FilterQuality::Nearest
    } else {
        FilterQuality::Bilinear
    };
    tiny_skia::Pattern::new(img.as_ref(), spread, quality, opacity, ts)
}

fn fill_path_with_shader(
    target: &mut FillTarget<'_>,
    shader: Shader<'_>,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    if !is_custom_blend_mode(blend_mode) {
        let paint = SkiaPaint {
            shader,
            blend_mode: map_blend_mode(blend_mode),
            anti_alias: true,
            ..SkiaPaint::default()
        };
        target.pixmap.fill_path(
            target.path,
            &paint,
            target.fill_rule,
            target.transform,
            target.clip_mask,
        );
        return Ok(());
    }

    let Some((rx, ry, rw, rh)) = transformed_path_clamped_rect(
        target.path,
        target.transform,
        target.pixmap.width(),
        target.pixmap.height(),
    ) else {
        return Ok(());
    };
    let (mut scratch, _res) = alloc_budgeted_pixmap(target.budget, rw, rh)?;
    let local_ts = target.transform.post_translate(-(rx as f32), -(ry as f32));
    let paint = SkiaPaint {
        shader,
        blend_mode: SkiaBlendMode::SourceOver,
        anti_alias: true,
        ..SkiaPaint::default()
    };
    scratch.fill_path(target.path, &paint, target.fill_rule, local_ts, None);
    composite_custom_blend(
        target.pixmap,
        &scratch,
        rx,
        ry,
        1.0,
        blend_mode,
        target.clip_mask,
    );
    Ok(())
}

fn paint_procedural_gradient(
    target: &mut FillTarget<'_>,
    stops: &[GradientStop],
    grad_ts: Transform2D,
    is_angular: bool,
    opacity: f32,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let Some((rx, ry, rw, rh)) = transformed_path_clamped_rect(
        target.path,
        target.transform,
        target.pixmap.width(),
        target.pixmap.height(),
    ) else {
        return Ok(());
    };
    let Some(inv_canvas) = target.transform.invert() else {
        return Ok(());
    };
    let (mut scratch, _pix_res) = alloc_budgeted_pixmap(target.budget, rw, rh)?;
    let (mut shape_mask, _mask_res) = alloc_budgeted_mask(target.budget, rw, rh)?;
    let local_ts = target.transform.post_translate(-(rx as f32), -(ry as f32));
    shape_mask.fill_path(target.path, target.fill_rule, true, local_ts);

    let sorted_stops = sort_gradient_stops(stops);
    let inv_w = 1.0 / target.node_w.max(1e-4);
    let inv_h = 1.0 / target.node_h.max(1e-4);
    let mask_data = shape_mask.data();
    let scratch_pixels = scratch.pixels_mut();
    let rw_usize = rw as usize;

    for ly in 0..rh as usize {
        let cy = ry as f32 + ly as f32 + 0.5;
        let row = ly * rw_usize;
        for lx in 0..rw_usize {
            let cov = mask_data[row + lx];
            if cov == 0 {
                continue;
            }
            let cx = rx as f32 + lx as f32 + 0.5;
            let mut pt = Point::from_xy(cx, cy);
            inv_canvas.map_point(&mut pt);
            let u = pt.x * inv_w;
            let v = pt.y * inv_h;
            let gx = grad_ts.m00 * u + grad_ts.m01 * v + grad_ts.m02;
            let gy = grad_ts.m10 * u + grad_ts.m11 * v + grad_ts.m12;
            let param = if is_angular {
                (gy - 0.5).atan2(gx - 0.5).rem_euclid(TAU) / TAU
            } else {
                ((gx - 0.5).abs() + (gy - 0.5).abs()) * 2.0
            };
            let cov_f = f32::from(cov) / 255.0;
            let color = sample_sorted_gradient_stops(&sorted_stops, param, opacity * cov_f);
            scratch_pixels[row + lx] = color_to_premul_u8(color, 1.0);
        }
    }

    if is_custom_blend_mode(blend_mode) {
        composite_custom_blend(
            target.pixmap,
            &scratch,
            rx,
            ry,
            1.0,
            blend_mode,
            target.clip_mask,
        );
    } else {
        let pp = PixmapPaint {
            opacity: 1.0,
            blend_mode: map_blend_mode(blend_mode),
            quality: FilterQuality::Nearest,
        };
        target.pixmap.draw_pixmap(
            rx,
            ry,
            scratch.as_ref(),
            &pp,
            Transform::identity(),
            target.clip_mask,
        );
    }
    Ok(())
}

pub(crate) fn paint_fill(
    target: &mut FillTarget<'_>,
    paint: &Paint,
    node_id: &str,
    decoded_image: Option<&Pixmap>,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<()> {
    if !paint.visible || paint.opacity <= 0.0 {
        return Ok(());
    }
    let opacity = paint.opacity.clamp(0.0, 1.0);
    match &paint.kind {
        PaintKind::Solid { color, .. } => {
            let shader = Shader::SolidColor(color_to_skia(*color, opacity));
            fill_path_with_shader(target, shader, paint.blend_mode)
        }
        PaintKind::GradientLinear { stops, transform } => {
            if let Some(shader) = build_linear_gradient_shader(
                stops,
                *transform,
                target.node_w,
                target.node_h,
                opacity,
            ) {
                fill_path_with_shader(target, shader, paint.blend_mode)?;
            }
            Ok(())
        }
        PaintKind::GradientRadial { stops, transform } => {
            if let Some(shader) = build_radial_gradient_shader(
                stops,
                *transform,
                target.node_w,
                target.node_h,
                opacity,
            ) {
                fill_path_with_shader(target, shader, paint.blend_mode)?;
            }
            Ok(())
        }
        PaintKind::GradientAngular { stops, transform } => {
            paint_procedural_gradient(target, stops, *transform, true, opacity, paint.blend_mode)
        }
        PaintKind::GradientDiamond { stops, transform } => {
            paint_procedural_gradient(target, stops, *transform, false, opacity, paint.blend_mode)
        }
        PaintKind::Image {
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
            ..
        } => {
            let Some(img) = decoded_image else {
                return Ok(());
            };
            let filtered_owned = match filters {
                Some(f) if !image_filters_are_identity(*f) => {
                    Some(apply_image_filters(img, *f, target.budget)?)
                }
                _ => None,
            };
            let active_img = filtered_owned.as_ref().map_or(img, |(p, _)| p);
            let shader = build_image_shader(
                active_img,
                *scale_mode,
                *image_transform,
                *scaling_factor,
                target.node_w,
                target.node_h,
                target.transform,
                opacity,
            );
            if *scale_mode == ImageScaleMode::Fit {
                let iw = active_img.width().max(1) as f32;
                let ih = active_img.height().max(1) as f32;
                let nw = target.node_w.max(1e-4);
                let nh = target.node_h.max(1e-4);
                let s = (nw / iw).min(nh / ih);
                let fit_w = iw * s;
                let fit_h = ih * s;
                let tx = (nw - fit_w) * 0.5;
                let ty = (nh - fit_h) * 0.5;
                let Some(fit_rect) = Rect::from_xywh(tx, ty, fit_w, fit_h) else {
                    return Ok(());
                };
                let fit_path = PathBuilder::from_rect(fit_rect);
                let (mut fit_mask, _fit_res) = alloc_budgeted_mask(
                    target.budget,
                    target.pixmap.width(),
                    target.pixmap.height(),
                )?;
                fit_mask.fill_path(&fit_path, FillRule::Winding, true, target.transform);
                if let Some(existing) = target.clip_mask
                    && fit_mask.width() == existing.width()
                    && fit_mask.height() == existing.height()
                {
                    for (a, &b) in fit_mask.data_mut().iter_mut().zip(existing.data().iter()) {
                        *a = ((u16::from(*a) * u16::from(b) + 127) / 255) as u8;
                    }
                }
                let mut sub_target = FillTarget {
                    pixmap: target.pixmap,
                    path: target.path,
                    fill_rule: target.fill_rule,
                    transform: target.transform,
                    node_w: target.node_w,
                    node_h: target.node_h,
                    clip_mask: Some(&fit_mask),
                    budget: target.budget,
                };
                return fill_path_with_shader(&mut sub_target, shader, paint.blend_mode);
            }
            fill_path_with_shader(target, shader, paint.blend_mode)
        }
        PaintKind::Pattern { .. } => {
            diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: "pattern paint is unsupported during rasterization".to_owned(),
            });
            Ok(())
        }
        PaintKind::Video { poster_hash, .. } => {
            diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: "video paint rendered via static poster fallback".to_owned(),
            });
            if poster_hash.is_some()
                && let Some(poster) = decoded_image
            {
                let shader = build_image_shader(
                    poster,
                    ImageScaleMode::Fill,
                    None,
                    1.0,
                    target.node_w,
                    target.node_h,
                    target.transform,
                    opacity,
                );
                fill_path_with_shader(target, shader, paint.blend_mode)?;
            }
            Ok(())
        }
        PaintKind::Custom { kind, .. } => {
            diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("custom paint `{kind}` is unsupported during rasterization"),
            });
            Ok(())
        }
    }
}

fn build_skia_stroke(stroke: &Stroke, width: f32) -> SkiaStroke {
    let line_cap = match stroke.cap {
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => LineCap::Butt,
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
    };
    let line_join = match stroke.join {
        StrokeJoin::Miter => LineJoin::Miter,
        StrokeJoin::Bevel => LineJoin::Bevel,
        StrokeJoin::Round => LineJoin::Round,
    };
    let dash = if !stroke.dash_pattern.is_empty() {
        let mut arr: Vec<f32> = stroke
            .dash_pattern
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if arr.len() & 1 == 1 {
            let copy = arr.clone();
            arr.extend(copy);
        }
        StrokeDash::new(arr, 0.0)
    } else {
        None
    };
    SkiaStroke {
        width: width.max(0.0),
        miter_limit: stroke.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash,
    }
}

fn has_distinct_per_side_weights(sw: StrokeWeights, base: f32) -> bool {
    let eps = 1e-4;
    (sw.top - base).abs() > eps
        || (sw.right - base).abs() > eps
        || (sw.bottom - base).abs() > eps
        || (sw.left - base).abs() > eps
}

#[allow(clippy::too_many_arguments)]
fn push_elliptical_rounded_rect(
    pb: &mut PathBuilder,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rx_tl: f32,
    ry_tl: f32,
    rx_tr: f32,
    ry_tr: f32,
    rx_br: f32,
    ry_br: f32,
    rx_bl: f32,
    ry_bl: f32,
    smoothing: f32,
) {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let clean_pair = |rx: f32, ry: f32| -> (f32, f32) {
        let rx = if rx.is_finite() { rx.max(0.0) } else { 0.0 };
        let ry = if ry.is_finite() { ry.max(0.0) } else { 0.0 };
        if rx <= 1e-4 || ry <= 1e-4 {
            (0.0, 0.0)
        } else {
            (rx, ry)
        }
    };
    let (mut rx_tl, mut ry_tl) = clean_pair(rx_tl, ry_tl);
    let (mut rx_tr, mut ry_tr) = clean_pair(rx_tr, ry_tr);
    let (mut rx_br, mut ry_br) = clean_pair(rx_br, ry_br);
    let (mut rx_bl, mut ry_bl) = clean_pair(rx_bl, ry_bl);

    if rx_tl <= 1e-4 && rx_tr <= 1e-4 && rx_br <= 1e-4 && rx_bl <= 1e-4 {
        if let Some(rect) = Rect::from_xywh(x, y, w, h) {
            pb.push_rect(rect);
        }
        return;
    }

    let mut scale = 1.0_f32;
    if rx_tl + rx_tr > w {
        scale = scale.min(w / (rx_tl + rx_tr));
    }
    if rx_bl + rx_br > w {
        scale = scale.min(w / (rx_bl + rx_br));
    }
    if ry_tl + ry_bl > h {
        scale = scale.min(h / (ry_tl + ry_bl));
    }
    if ry_tr + ry_br > h {
        scale = scale.min(h / (ry_tr + ry_br));
    }
    rx_tl *= scale;
    ry_tl *= scale;
    rx_tr *= scale;
    ry_tr *= scale;
    rx_br *= scale;
    ry_br *= scale;
    rx_bl *= scale;
    ry_bl *= scale;

    let s = if smoothing.is_finite() {
        smoothing.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let kappa = 0.552_284_8_f32;
    let ext_factor = 1.0 + s * 0.52;
    let handle_ratio = kappa + s * 0.12;

    let clamp_ext = |r: f32, other: f32, edge: f32| -> f32 {
        let max_shoulder = (edge - other).max(r);
        (r * ext_factor).min(max_shoulder).min(edge * 0.5)
    };

    let tl_x = clamp_ext(rx_tl, rx_tr, w);
    let tr_x = clamp_ext(rx_tr, rx_tl, w);
    let tr_y = clamp_ext(ry_tr, ry_br, h);
    let br_y = clamp_ext(ry_br, ry_tr, h);
    let br_x = clamp_ext(rx_br, rx_bl, w);
    let bl_x = clamp_ext(rx_bl, rx_br, w);
    let bl_y = clamp_ext(ry_bl, ry_tl, h);
    let tl_y = clamp_ext(ry_tl, ry_bl, h);

    let x1 = x + w;
    let y1 = y + h;
    pb.move_to(x + tl_x, y);
    pb.line_to(x1 - tr_x, y);
    if rx_tr > 1e-4 && ry_tr > 1e-4 {
        pb.cubic_to(
            x1 - tr_x + tr_x * handle_ratio,
            y,
            x1,
            y + tr_y - tr_y * handle_ratio,
            x1,
            y + tr_y,
        );
    }
    pb.line_to(x1, y1 - br_y);
    if rx_br > 1e-4 && ry_br > 1e-4 {
        pb.cubic_to(
            x1,
            y1 - br_y + br_y * handle_ratio,
            x1 - br_x + br_x * handle_ratio,
            y1,
            x1 - br_x,
            y1,
        );
    }
    pb.line_to(x + bl_x, y1);
    if rx_bl > 1e-4 && ry_bl > 1e-4 {
        pb.cubic_to(
            x + bl_x - bl_x * handle_ratio,
            y1,
            x,
            y1 - bl_y + bl_y * handle_ratio,
            x,
            y1 - bl_y,
        );
    }
    pb.line_to(x, y + tl_y);
    if rx_tl > 1e-4 && ry_tl > 1e-4 {
        pb.cubic_to(
            x,
            y + tl_y - tl_y * handle_ratio,
            x + tl_x - tl_x * handle_ratio,
            y,
            x + tl_x,
            y,
        );
    }
    pb.close();
}

fn build_per_side_stroke_path(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
    sw: StrokeWeights,
    align: StrokeAlign,
) -> Option<(Path, FillRule)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    let top = clean(sw.top);
    let right = clean(sw.right);
    let bottom = clean(sw.bottom);
    let left = clean(sw.left);
    if top <= 0.0 && right <= 0.0 && bottom <= 0.0 && left <= 0.0 {
        return None;
    }

    let mut tl = clean(radii.top_left);
    let mut tr = clean(radii.top_right);
    let mut br = clean(radii.bottom_right);
    let mut bl = clean(radii.bottom_left);
    let mut base_scale = 1.0_f32;
    if tl + tr > w {
        base_scale = base_scale.min(w / (tl + tr));
    }
    if bl + br > w {
        base_scale = base_scale.min(w / (bl + br));
    }
    if tl + bl > h {
        base_scale = base_scale.min(h / (tl + bl));
    }
    if tr + br > h {
        base_scale = base_scale.min(h / (tr + br));
    }
    tl *= base_scale;
    tr *= base_scale;
    br *= base_scale;
    bl *= base_scale;

    let (ot, or_, ob, ol, it, ir, ib, il) = match align {
        StrokeAlign::Inside => (0.0, 0.0, 0.0, 0.0, top, right, bottom, left),
        StrokeAlign::Center => (
            top * 0.5,
            right * 0.5,
            bottom * 0.5,
            left * 0.5,
            top * 0.5,
            right * 0.5,
            bottom * 0.5,
            left * 0.5,
        ),
        StrokeAlign::Outside => (top, right, bottom, left, 0.0, 0.0, 0.0, 0.0),
    };

    let ow = w + ol + or_;
    let oh = h + ot + ob;
    if ow <= 0.0 || oh <= 0.0 {
        return None;
    }
    let out_r = |r: f32, offset: f32| if r > 1e-4 { r + offset } else { 0.0 };
    let mut pb = PathBuilder::new();
    push_elliptical_rounded_rect(
        &mut pb,
        -ol,
        -ot,
        ow,
        oh,
        out_r(tl, ol),
        out_r(tl, ot),
        out_r(tr, or_),
        out_r(tr, ot),
        out_r(br, or_),
        out_r(br, ob),
        out_r(bl, ol),
        out_r(bl, ob),
        smoothing,
    );

    let iw = (w - il - ir).max(0.0);
    let ih = (h - it - ib).max(0.0);
    if iw > 0.0 && ih > 0.0 {
        push_elliptical_rounded_rect(
            &mut pb,
            il,
            it,
            iw,
            ih,
            (tl - il).max(0.0),
            (tl - it).max(0.0),
            (tr - ir).max(0.0),
            (tr - it).max(0.0),
            (br - ir).max(0.0),
            (br - ib).max(0.0),
            (bl - il).max(0.0),
            (bl - ib).max(0.0),
            smoothing,
        );
        pb.finish().map(|p| (p, FillRule::EvenOdd))
    } else {
        pb.finish().map(|p| (p, FillRule::Winding))
    }
}

fn unit_vec(dx: f32, dy: f32) -> Option<(f32, f32)> {
    let len_sq = dx * dx + dy * dy;
    if !len_sq.is_finite() || len_sq <= 1e-12 {
        return None;
    }
    let inv = 1.0 / len_sq.sqrt();
    Some((dx * inv, dy * inv))
}

fn extract_open_subpath_endpoints(path: &Path) -> Vec<(Point, (f32, f32))> {
    let mut endpoints = Vec::new();
    let mut start: Option<Point> = None;
    let mut curr = Point::from_xy(0.0, 0.0);
    let mut first_dir: Option<(f32, f32)> = None;
    let mut last_dir: Option<(f32, f32)> = None;
    let mut closed = false;

    let flush = |endpoints: &mut Vec<(Point, (f32, f32))>,
                 start: Option<Point>,
                 curr: Point,
                 first_dir: Option<(f32, f32)>,
                 last_dir: Option<(f32, f32)>,
                 closed: bool| {
        if !closed && let (Some(p_start), Some(d_start), Some(d_end)) = (start, first_dir, last_dir)
        {
            endpoints.push((p_start, d_start));
            endpoints.push((curr, d_end));
        }
    };

    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                flush(&mut endpoints, start, curr, first_dir, last_dir, closed);
                start = Some(p);
                curr = p;
                first_dir = None;
                last_dir = None;
                closed = false;
            }
            PathSegment::LineTo(p) => {
                if start.is_none() || closed {
                    start = Some(curr);
                    first_dir = None;
                    last_dir = None;
                    closed = false;
                }
                if first_dir.is_none() {
                    first_dir = unit_vec(curr.x - p.x, curr.y - p.y);
                }
                if let Some(d) = unit_vec(p.x - curr.x, p.y - curr.y) {
                    last_dir = Some(d);
                }
                curr = p;
            }
            PathSegment::QuadTo(c, p) => {
                if start.is_none() || closed {
                    start = Some(curr);
                    first_dir = None;
                    last_dir = None;
                    closed = false;
                }
                if first_dir.is_none() {
                    first_dir = unit_vec(curr.x - c.x, curr.y - c.y)
                        .or_else(|| unit_vec(curr.x - p.x, curr.y - p.y));
                }
                if let Some(d) =
                    unit_vec(p.x - c.x, p.y - c.y).or_else(|| unit_vec(p.x - curr.x, p.y - curr.y))
                {
                    last_dir = Some(d);
                }
                curr = p;
            }
            PathSegment::CubicTo(c1, c2, p) => {
                if start.is_none() || closed {
                    start = Some(curr);
                    first_dir = None;
                    last_dir = None;
                    closed = false;
                }
                if first_dir.is_none() {
                    first_dir = unit_vec(curr.x - c1.x, curr.y - c1.y)
                        .or_else(|| unit_vec(curr.x - c2.x, curr.y - c2.y))
                        .or_else(|| unit_vec(curr.x - p.x, curr.y - p.y));
                }
                if let Some(d) = unit_vec(p.x - c2.x, p.y - c2.y)
                    .or_else(|| unit_vec(p.x - c1.x, p.y - c1.y))
                    .or_else(|| unit_vec(p.x - curr.x, p.y - curr.y))
                {
                    last_dir = Some(d);
                }
                curr = p;
            }
            PathSegment::Close => {
                closed = true;
                if let Some(s) = start {
                    curr = s;
                }
            }
        }
    }
    flush(&mut endpoints, start, curr, first_dir, last_dir, closed);
    endpoints
}

pub(crate) fn build_arrow_caps_path_budgeted(
    path: &Path,
    stroke: &Stroke,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    if !matches!(stroke.cap, StrokeCap::LineArrow | StrokeCap::TriangleArrow)
        || !stroke.weight.is_finite()
        || stroke.weight <= 0.0
    {
        return Ok(None);
    }
    let endpoints = extract_open_subpath_endpoints(path);
    if endpoints.is_empty() {
        return Ok(None);
    }
    let est_bytes = endpoints
        .len()
        .checked_mul(4)
        .and_then(|n| n.checked_mul(STROKE_PLAIN_SEGMENT_EST_BYTES))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    let raw_res = budget.try_reserve(est_bytes)?;
    let w = stroke.weight.max(1.0);
    let arrow_len = w * 3.0;
    let arrow_half_w = w * 1.5;

    let mut pb = PathBuilder::new();
    for (tip, (dx, dy)) in endpoints {
        let perp_x = -dy;
        let perp_y = dx;
        let base_x = tip.x - dx * arrow_len;
        let base_y = tip.y - dy * arrow_len;
        let w1_x = base_x + perp_x * arrow_half_w;
        let w1_y = base_y + perp_y * arrow_half_w;
        let w2_x = base_x - perp_x * arrow_half_w;
        let w2_y = base_y - perp_y * arrow_half_w;

        match stroke.cap {
            StrokeCap::TriangleArrow => {
                pb.move_to(tip.x, tip.y);
                pb.line_to(w1_x, w1_y);
                pb.line_to(w2_x, w2_y);
                pb.close();
            }
            StrokeCap::LineArrow => {
                pb.move_to(w1_x, w1_y);
                pb.line_to(tip.x, tip.y);
                pb.line_to(w2_x, w2_y);
            }
            _ => {}
        }
    }

    let Some(raw) = pb.finish() else {
        return Ok(None);
    };
    match stroke.cap {
        StrokeCap::TriangleArrow => Ok(Some((raw, raw_res))),
        StrokeCap::LineArrow => {
            let mut chevron_stroke = SkiaStroke {
                width: stroke.weight,
                line_cap: LineCap::Round,
                line_join: LineJoin::Miter,
                miter_limit: stroke.miter_limit.max(4.0),
                dash: None,
            };
            let stroked =
                dash_and_stroke_budgeted(&raw, &[], &mut chevron_stroke, res_scale, budget)?;
            drop(raw);
            drop(raw_res);
            Ok(stroked)
        }
        _ => Ok(None),
    }
}

fn build_skia_order_rrect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
) -> Option<Path> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut tl = radii.top_left.max(0.0);
    let mut tr = radii.top_right.max(0.0);
    let mut br = radii.bottom_right.max(0.0);
    let mut bl = radii.bottom_left.max(0.0);
    if tl <= 1e-4 && tr <= 1e-4 && br <= 1e-4 && bl <= 1e-4 {
        return Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect);
    }
    let mut scale = 1.0_f32;
    if tl + tr > w {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h {
        scale = scale.min(h / (tr + br));
    }
    tl *= scale;
    tr *= scale;
    br *= scale;
    bl *= scale;
    let s = smoothing.clamp(0.0, 1.0);
    let k = 0.552_284_8_f32 + s * 0.12;
    let mut pb = PathBuilder::new();
    // Start at the top-left arc entry (x, y + tl) clockwise to match Skia RRect dash phase.
    pb.move_to(x, y + tl);
    if tl > 1e-4 {
        pb.cubic_to(x, y + tl - tl * k, x + tl - tl * k, y, x + tl, y);
    }
    pb.line_to(x + w - tr, y);
    if tr > 1e-4 {
        pb.cubic_to(
            x + w - tr + tr * k,
            y,
            x + w,
            y + tr - tr * k,
            x + w,
            y + tr,
        );
    }
    pb.line_to(x + w, y + h - br);
    if br > 1e-4 {
        pb.cubic_to(
            x + w,
            y + h - br + br * k,
            x + w - br + br * k,
            y + h,
            x + w - br,
            y + h,
        );
    }
    pb.line_to(x + bl, y + h);
    if bl > 1e-4 {
        pb.cubic_to(
            x + bl - bl * k,
            y + h,
            x,
            y + h - bl + bl * k,
            x,
            y + h - bl,
        );
    }
    pb.line_to(x, y + tl);
    pb.close();
    pb.finish()
}

const MAX_STROKE_DASH_REPEATS: f64 = 1_000_000.0;
const STROKE_SEGMENT_EST_BYTES: usize = 160;
const STROKE_PLAIN_SEGMENT_EST_BYTES: usize = 128;

fn estimate_path_upper_length_and_count(path: &Path) -> (f64, usize) {
    let dist = |a: Point, b: Point| -> f64 {
        let dx = f64::from(b.x) - f64::from(a.x);
        let dy = f64::from(b.y) - f64::from(a.y);
        dx.hypot(dy)
    };
    let mut total_len = 0.0_f64;
    let mut seg_count = 0_usize;
    let mut contour_start: Option<Point> = None;
    let mut cur: Option<Point> = None;
    for seg in path.segments() {
        seg_count = seg_count.saturating_add(1);
        match seg {
            PathSegment::MoveTo(p) => {
                contour_start = Some(p);
                cur = Some(p);
            }
            PathSegment::LineTo(p) => {
                if let Some(prev) = cur {
                    total_len += dist(prev, p);
                }
                cur = Some(p);
            }
            PathSegment::QuadTo(c, p) => {
                if let Some(prev) = cur {
                    total_len += dist(prev, c) + dist(c, p);
                }
                cur = Some(p);
            }
            PathSegment::CubicTo(c1, c2, p) => {
                if let Some(prev) = cur {
                    total_len += dist(prev, c1) + dist(c1, c2) + dist(c2, p);
                }
                cur = Some(p);
            }
            PathSegment::Close => {
                if let (Some(prev), Some(start)) = (cur, contour_start) {
                    total_len += dist(prev, start);
                }
                cur = contour_start;
            }
        }
    }
    (total_len, seg_count)
}

pub fn dash_and_stroke_budgeted(
    path: &Path,
    dash_pattern: &[f32],
    skia_stroke: &mut SkiaStroke,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    let (total_len, seg_count) = estimate_path_upper_length_and_count(path);
    if seg_count == 0 {
        return Ok(None);
    }

    if let Some(dash) = skia_stroke.dash.take() {
        if !total_len.is_finite() {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_segments",
                actual: u64::MAX,
                max: MAX_STROKE_DASH_REPEATS as u64,
            });
        }
        if total_len <= 1e-6 {
            return Ok(None);
        }
        let finite_pattern: Vec<f64> = dash_pattern
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(f64::from)
            .collect();
        let raw_period: f64 = finite_pattern.iter().copied().sum();
        let is_odd = finite_pattern.len() & 1 == 1;
        let cycle_entries = if is_odd {
            finite_pattern.len().saturating_mul(2)
        } else {
            finite_pattern.len()
        };
        let dash_period = if is_odd { raw_period * 2.0 } else { raw_period };
        if !dash_period.is_finite() || dash_period <= 0.0 {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_segments",
                actual: u64::MAX,
                max: MAX_STROKE_DASH_REPEATS as u64,
            });
        }
        let repeat_count = (total_len / dash_period).ceil();
        if !repeat_count.is_finite() || repeat_count > MAX_STROKE_DASH_REPEATS {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_segments",
                actual: if repeat_count.is_finite() && repeat_count >= 0.0 {
                    repeat_count as u64
                } else {
                    u64::MAX
                },
                max: MAX_STROKE_DASH_REPEATS as u64,
            });
        }
        let overflow_err = || DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        };
        let est_segments = (repeat_count as usize)
            .checked_mul(cycle_entries.max(1))
            .and_then(|n| n.checked_add(seg_count))
            .ok_or_else(overflow_err)?;
        let dash_est_bytes = est_segments
            .checked_mul(STROKE_SEGMENT_EST_BYTES)
            .ok_or_else(overflow_err)?;
        let dash_scratch_res = budget.try_reserve(dash_est_bytes)?;

        let Some(dashed_path) = path.dash(&dash, res_scale) else {
            return Err(DesignError::LimitExceeded {
                limit: "stroke_dash_expansion",
                actual: est_segments as u64,
                max: budget.limit_bytes() as u64,
            });
        };
        let stroke_est_bytes = dashed_path
            .verbs()
            .len()
            .max(est_segments)
            .checked_mul(STROKE_PLAIN_SEGMENT_EST_BYTES)
            .ok_or_else(overflow_err)?;
        let retained_res = budget.try_reserve(stroke_est_bytes)?;
        let stroked = dashed_path.stroke(skia_stroke, res_scale);
        drop(dashed_path);
        drop(dash_scratch_res);
        Ok(stroked.map(|p| (p, retained_res)))
    } else {
        let est_bytes = seg_count
            .checked_mul(STROKE_PLAIN_SEGMENT_EST_BYTES)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        let retained_res = budget.try_reserve(est_bytes)?;
        let stroked = path.stroke(skia_stroke, res_scale);
        Ok(stroked.map(|p| (p, retained_res)))
    }
}

pub(crate) fn paint_single_stroke(
    target: &mut FillTarget<'_>,
    node: &NodeRecord,
    stroke: &Stroke,
    decoded_image: Option<&Pixmap>,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<()> {
    if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
        return Ok(());
    }
    let is_open_shape = node.kind == NodeKind::Line;
    let is_rect_like = matches!(
        node.kind,
        NodeKind::Frame
            | NodeKind::Rectangle
            | NodeKind::RoundedRectangle
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Section
            | NodeKind::Image
    );

    if is_rect_like
        && let Some(sw) = node.stroke_weights
        && has_distinct_per_side_weights(sw, stroke.weight)
    {
        if let Some((contour_path, fill_rule)) = build_per_side_stroke_path(
            target.node_w,
            target.node_h,
            node.corner_radii,
            node.corner_smoothing,
            sw,
            stroke.align,
        ) {
            let mut sub_target = FillTarget {
                pixmap: target.pixmap,
                path: &contour_path,
                fill_rule,
                transform: target.transform,
                node_w: target.node_w,
                node_h: target.node_h,
                clip_mask: target.clip_mask,
                budget: target.budget,
            };
            paint_fill(
                &mut sub_target,
                &stroke.paint,
                node.id.as_str(),
                decoded_image,
                diagnostics,
            )?;
        }
        return Ok(());
    }

    if stroke.weight <= 0.0 {
        return Ok(());
    }

    let effective_align = if is_open_shape {
        StrokeAlign::Center
    } else {
        stroke.align
    };

    // Stroke dashed rect-like inside/outside strokes along the true inset/outset centerline.
    if is_rect_like
        && !stroke.dash_pattern.is_empty()
        && matches!(effective_align, StrokeAlign::Inside | StrokeAlign::Outside)
    {
        let half = stroke.weight * 0.5;
        let offset_path = match effective_align {
            StrokeAlign::Inside => {
                let iw = target.node_w - stroke.weight;
                let ih = target.node_h - stroke.weight;
                let ir = CornerRadii {
                    top_left: (node.corner_radii.top_left - half).max(0.0),
                    top_right: (node.corner_radii.top_right - half).max(0.0),
                    bottom_right: (node.corner_radii.bottom_right - half).max(0.0),
                    bottom_left: (node.corner_radii.bottom_left - half).max(0.0),
                };
                build_skia_order_rrect(half, half, iw, ih, ir, node.corner_smoothing)
            }
            StrokeAlign::Outside => {
                let ow = target.node_w + stroke.weight;
                let oh = target.node_h + stroke.weight;
                let adj = |r: f32| if r > 1e-4 { r + half } else { 0.0 };
                let or = CornerRadii {
                    top_left: adj(node.corner_radii.top_left),
                    top_right: adj(node.corner_radii.top_right),
                    bottom_right: adj(node.corner_radii.bottom_right),
                    bottom_left: adj(node.corner_radii.bottom_left),
                };
                build_skia_order_rrect(-half, -half, ow, oh, or, node.corner_smoothing)
            }
            StrokeAlign::Center => None,
        };
        if let Some(centerline) = offset_path {
            let mut skia_stroke = build_skia_stroke(stroke, stroke.weight);
            let (sx, sy) = target.transform.get_scale();
            let res_scale = sx.max(sy).max(1.0);
            if let Some((stroked_path, _stroked_res)) = dash_and_stroke_budgeted(
                &centerline,
                &stroke.dash_pattern,
                &mut skia_stroke,
                res_scale,
                target.budget,
            )? {
                let mut sub_target = FillTarget {
                    pixmap: target.pixmap,
                    path: &stroked_path,
                    fill_rule: FillRule::Winding,
                    transform: target.transform,
                    node_w: target.node_w,
                    node_h: target.node_h,
                    clip_mask: target.clip_mask,
                    budget: target.budget,
                };
                paint_fill(
                    &mut sub_target,
                    &stroke.paint,
                    node.id.as_str(),
                    decoded_image,
                    diagnostics,
                )?;
            }
            return Ok(());
        }
    }
    let stroke_width = match effective_align {
        StrokeAlign::Center => stroke.weight,
        StrokeAlign::Inside | StrokeAlign::Outside => stroke.weight * 2.0,
    };
    let mut skia_stroke = build_skia_stroke(stroke, stroke_width);
    let (sx, sy) = target.transform.get_scale();
    let res_scale = sx.max(sy).max(1.0);
    let Some((stroked_path, _stroked_res)) = dash_and_stroke_budgeted(
        target.path,
        &stroke.dash_pattern,
        &mut skia_stroke,
        res_scale,
        target.budget,
    )?
    else {
        return Ok(());
    };

    match effective_align {
        StrokeAlign::Center => {
            let mut sub_target = FillTarget {
                pixmap: target.pixmap,
                path: &stroked_path,
                fill_rule: FillRule::Winding,
                transform: target.transform,
                node_w: target.node_w,
                node_h: target.node_h,
                clip_mask: target.clip_mask,
                budget: target.budget,
            };
            paint_fill(
                &mut sub_target,
                &stroke.paint,
                node.id.as_str(),
                decoded_image,
                diagnostics,
            )?;
        }
        StrokeAlign::Inside | StrokeAlign::Outside => {
            let (mut align_mask, _res) =
                alloc_budgeted_mask(target.budget, target.pixmap.width(), target.pixmap.height())?;
            align_mask.fill_path(target.path, target.fill_rule, true, target.transform);
            if effective_align == StrokeAlign::Outside {
                align_mask.invert();
            }
            if let Some(existing) = target.clip_mask {
                for (a, b) in align_mask.data_mut().iter_mut().zip(existing.data().iter()) {
                    *a = ((u16::from(*a) * u16::from(*b) + 127) / 255) as u8;
                }
            }
            let mut sub_target = FillTarget {
                pixmap: target.pixmap,
                path: &stroked_path,
                fill_rule: FillRule::Winding,
                transform: target.transform,
                node_w: target.node_w,
                node_h: target.node_h,
                clip_mask: Some(&align_mask),
                budget: target.budget,
            };
            paint_fill(
                &mut sub_target,
                &stroke.paint,
                node.id.as_str(),
                decoded_image,
                diagnostics,
            )?;
        }
    }

    if let Some((arrow_path, _arrow_res)) =
        build_arrow_caps_path_budgeted(target.path, stroke, res_scale, target.budget)?
    {
        let mut arrow_target = FillTarget {
            pixmap: target.pixmap,
            path: &arrow_path,
            fill_rule: FillRule::Winding,
            transform: target.transform,
            node_w: target.node_w,
            node_h: target.node_h,
            clip_mask: target.clip_mask,
            budget: target.budget,
        };
        paint_fill(
            &mut arrow_target,
            &stroke.paint,
            node.id.as_str(),
            decoded_image,
            diagnostics,
        )?;
    }

    Ok(())
}
