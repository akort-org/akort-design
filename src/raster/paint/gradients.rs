use std::f32::consts::TAU;

use tiny_skia::{
    BlendMode as SkiaBlendMode, Color, FilterQuality, GradientStop as SkiaGradientStop,
    LinearGradient, Paint as SkiaPaint, Path, Pixmap, PixmapPaint, Point, RadialGradient, Shader,
    SpreadMode, Transform,
};

use super::{
    FillTarget, color_to_premul_u8, color_to_skia, composite_custom_blend, crop_to_rows,
    is_custom_blend_mode, map_blend_mode,
};
use crate::error::DesignResult;
use crate::ir::{
    BlendMode, CapabilityDiagnostic, ColorRgba, GradientStop, Paint, PaintKind, Transform2D,
};
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::image_levels::{ImageSpace, stored};
use crate::raster::{alloc_budgeted_mask, alloc_budgeted_pixmap, transform2d_to_skia};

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

pub(super) fn transformed_path_clamped_rect(
    path: &Path,
    transform: Transform,
    canvas_w: u32,
    canvas_h: u32,
) -> Option<(i32, i32, u32, u32)> {
    let transformed = path.clone().transform(transform)?;
    let b = transformed.bounds();
    let min_x = (b.left().floor() as i32).saturating_sub(1).max(0);
    let min_y = (b.top().floor() as i32).saturating_sub(1).max(0);
    let max_x = (b.right().ceil() as i32)
        .saturating_add(1)
        .min(canvas_w as i32);
    let max_y = (b.bottom().ceil() as i32)
        .saturating_add(1)
        .min(canvas_h as i32);
    if min_x >= max_x || min_y >= max_y {
        return None;
    }
    Some((min_x, min_y, (max_x - min_x) as u32, (max_y - min_y) as u32))
}

pub(crate) fn build_linear_gradient_shader(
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

pub(crate) fn build_radial_gradient_shader(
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

/// Lengths of the shortest and longest axis of a unit circle under `ts`.
fn singular_values(ts: Transform) -> [f32; 2] {
    let squares = ts.sx * ts.sx + ts.kx * ts.kx + ts.ky * ts.ky + ts.sy * ts.sy;
    let det = (ts.sx * ts.sy - ts.kx * ts.ky).abs();
    let spread = (squares * squares - 4.0 * det * det).max(0.0).sqrt();
    let longest = ((squares + spread) * 0.5).sqrt();
    let shortest = if longest > 0.0 { det / longest } else { 0.0 };
    [shortest, longest]
}

/// Stretches `img` over the node.
fn build_inline_shader(
    img: &Pixmap,
    [node_w, node_h]: [f32; 2],
    world_ts: Transform,
    opacity: f32,
) -> Shader<'_> {
    let [across, down] = [(node_w, img.width()), (node_h, img.height())]
        .map(|(side, texels)| side.max(1e-4) / texels as f32);
    let ts = Transform::from_scale(across, down);
    let quality = if singular_values(world_ts.pre_concat(ts))[0] > 1.000_001 {
        FilterQuality::Nearest
    } else {
        FilterQuality::Bilinear
    };
    tiny_skia::Pattern::new(img.as_ref(), SpreadMode::Pad, quality, opacity, ts)
}

/// The pixels behind an image paint.
#[derive(Clone, Copy)]
pub(crate) enum PaintImage<'i> {
    /// The premultiplied level of an image that `space` reads, with one texel per pass.
    Placed(&'i Pixmap, &'i ImageSpace),
    /// Pixels of the scene itself, which keep one filtered sample per canvas pixel.
    Inline(&'i Pixmap),
}

/// Averages what the four passes store in each pixel of `out`, whose top left corner is canvas pixel `origin`.
fn sample_passes(
    out: &mut Pixmap,
    origin: [i32; 2],
    level: &Pixmap,
    space: &ImageSpace,
    opacity: f32,
) {
    let texels = level.data().as_chunks::<4>().0;
    let (width, out_width) = (level.width() as usize, out.width() as usize);
    for (index, pixel) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let at = [
            origin[0] + (index % out_width) as i32,
            origin[1] + (index / out_width) as i32,
        ];
        let mut sums = [2_u16; 4];
        let read = (0..PASS_COUNT).filter_map(|pass| space.texel(at, pass));
        for [x, y] in read {
            let source = stored(texels[y as usize * width + x as usize], opacity);
            for (sum, channel) in sums.iter_mut().zip(source) {
                *sum += u16::from(channel);
            }
        }
        *pixel = sums.map(|sum| (sum / 4) as u8);
    }
}

fn fill_with_placed_image(
    target: &mut FillTarget<'_>,
    level: &Pixmap,
    space: &ImageSpace,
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
    let (left, mut top) = (rx as u32, ry as u32);
    let mut bottom = top + rh;
    if let Some((first, end)) = target.rows {
        top = top.max(first);
        bottom = bottom.min(end);
    }
    if top >= bottom {
        return Ok(());
    }
    let Some(device_path) = target.path.clone().transform(target.transform) else {
        return Ok(());
    };
    let (mut scratch, _res) = alloc_budgeted_pixmap(target.budget, rw, bottom - top)?;
    let origin = [left, top].map(u32::cast_signed);
    sample_passes(&mut scratch, origin, level, space, opacity);
    let shader = tiny_skia::Pattern::new(
        scratch.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Nearest,
        1.0,
        Transform::from_translate(left as f32, top as f32),
    );
    let mut device_target = FillTarget {
        pixmap: target.pixmap,
        path: &device_path,
        fill_rule: target.fill_rule,
        transform: Transform::identity(),
        node_w: target.node_w,
        node_h: target.node_h,
        clip_mask: target.clip_mask,
        rows: target.rows,
        budget: target.budget,
    };
    fill_path_with_shader(&mut device_target, shader, blend_mode)
}

fn fill_with_image(
    target: &mut FillTarget<'_>,
    image: PaintImage<'_>,
    paint: &Paint,
    opacity: f32,
) -> DesignResult<()> {
    let pixels = match image {
        PaintImage::Placed(level, space) => {
            return fill_with_placed_image(target, level, space, opacity, paint.blend_mode);
        }
        PaintImage::Inline(pixels) => pixels,
    };
    let node_size = [target.node_w, target.node_h];
    let shader = build_inline_shader(pixels, node_size, target.transform, opacity);
    fill_path_with_shader(target, shader, paint.blend_mode)
}

fn fill_path_with_shader(
    target: &mut FillTarget<'_>,
    shader: Shader<'_>,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    if !is_custom_blend_mode(blend_mode) {
        let mut paint = SkiaPaint {
            shader,
            blend_mode: map_blend_mode(blend_mode),
            anti_alias: true,
            ..SkiaPaint::default()
        };
        let cropped = target
            .rows
            .and_then(|(top, bottom)| crop_to_rows(target.path, target.transform, top..bottom));
        if let Some(device_path) = cropped {
            paint.shader.transform(target.transform);
            target.pixmap.fill_path(
                &device_path,
                &paint,
                target.fill_rule,
                Transform::identity(),
                target.clip_mask,
            );
            return Ok(());
        }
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
    image: Option<PaintImage<'_>>,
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
        PaintKind::Image { .. } => match image {
            Some(image) => fill_with_image(target, image, paint, opacity),
            None => Ok(()),
        },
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
                && let Some(poster) = image
            {
                fill_with_image(target, poster, paint, opacity)?;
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

#[cfg(test)]
#[path = "gradients_tests.rs"]
mod tests;
