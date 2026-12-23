use std::f32::consts::TAU;

use tiny_skia::{
    BlendMode as SkiaBlendMode, Color, FillRule, FilterQuality, GradientStop as SkiaGradientStop,
    LinearGradient, Paint as SkiaPaint, Path, PathBuilder, Pixmap, PixmapPaint, Point,
    RadialGradient, Rect, Shader, SpreadMode, Transform,
};

use super::filters::image_filters_are_identity;
use super::{
    FillTarget, apply_image_filters, color_to_premul_u8, color_to_skia, composite_custom_blend,
    crop_to_rows, is_custom_blend_mode, map_blend_mode,
};
use crate::error::DesignResult;
use crate::ir::{
    BlendMode, CapabilityDiagnostic, ColorRgba, GradientStop, ImageScaleMode, Paint, PaintKind,
    Transform2D,
};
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

fn image_to_node(
    scale_mode: ImageScaleMode,
    image_transform: Option<Transform2D>,
    scaling_factor: f32,
    [node_w, node_h]: [f32; 2],
    [image_w, image_h]: [f32; 2],
) -> Transform {
    let iw = image_w.max(1.0);
    let ih = image_h.max(1.0);
    let nw = node_w.max(1e-4);
    let nh = node_h.max(1e-4);

    match scale_mode {
        ImageScaleMode::Fill => {
            let s = (nw / iw).max(nh / ih);
            let tx = (nw - iw * s) * 0.5;
            let ty = (nh - ih * s) * 0.5;
            Transform::from_row(s, 0.0, 0.0, s, tx, ty)
        }
        ImageScaleMode::Fit => {
            let s = (nw / iw).min(nh / ih);
            let tx = (nw - iw * s) * 0.5;
            let ty = (nh - ih * s) * 0.5;
            Transform::from_row(s, 0.0, 0.0, s, tx, ty)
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
            box_scale.pre_concat(base).pre_concat(inv_img)
        }
        ImageScaleMode::Tile => {
            let s = if scaling_factor.is_finite() && scaling_factor > 0.0 {
                scaling_factor
            } else {
                1.0
            };
            Transform::from_scale(s, s)
        }
    }
}

impl PaintKind {
    /// Scale mode, transform and scaling factor of an image paint; a video poster fills its node.
    fn image_placement(&self) -> Option<(ImageScaleMode, Option<Transform2D>, f32)> {
        match self {
            Self::Image {
                scale_mode,
                image_transform,
                scaling_factor,
                ..
            } => Some((*scale_mode, *image_transform, *scaling_factor)),
            Self::Video { .. } => Some((ImageScaleMode::Fill, None, 1.0)),
            _ => None,
        }
    }

    /// Image pixels to node-local units; `None` for paints without an image.
    fn image_to_node(&self, node_size: [f32; 2], image_size: [f32; 2]) -> Option<Transform> {
        let (scale_mode, transform, factor) = self.image_placement()?;
        Some(image_to_node(
            scale_mode, transform, factor, node_size, image_size,
        ))
    }

    /// Image pixels to canvas pixels, where `canvas` maps node-local units; `None` for paints without an image.
    pub(crate) fn image_to_canvas(
        &self,
        node_size: [f32; 2],
        canvas: Transform,
        image_size: [f32; 2],
    ) -> Option<Transform> {
        Some(canvas.pre_concat(self.image_to_node(node_size, image_size)?))
    }

    /// Whether an image of `image_size` is drawn below its own size, where a missing thumbnail is reported; does not affect sampling.
    pub(crate) fn is_minified(
        &self,
        node_size: [f32; 2],
        canvas: Transform,
        image_size: [f32; 2],
    ) -> bool {
        self.image_to_canvas(node_size, canvas, image_size)
            .is_some_and(|ts| singular_values(ts)[0] < ImageScaleMode::MINIFIED_BELOW)
    }

    /// Whether a thumbnail has enough pixels for the drawn size; tiles are sized in source pixels, so never for them.
    pub(crate) fn thumbnail_covers(
        &self,
        node_size: [f32; 2],
        canvas: Transform,
        thumbnail_size: [f32; 2],
    ) -> bool {
        !self.repeats_image()
            && self
                .image_to_canvas(node_size, canvas, thumbnail_size)
                .is_some_and(|ts| singular_values(ts)[1] <= ImageScaleMode::THUMBNAIL_COVERS_UP_TO)
    }

    /// Whether the image is repeated beyond its edges instead of extended by its edge pixels.
    pub(crate) fn repeats_image(&self) -> bool {
        matches!(
            self,
            Self::Image {
                scale_mode: ImageScaleMode::Tile,
                ..
            }
        )
    }
}

fn pixmap_size(img: &Pixmap) -> [f32; 2] {
    [img.width() as f32, img.height() as f32]
}

fn build_image_shader<'a>(
    img: &'a Pixmap,
    kind: &PaintKind,
    node_size: [f32; 2],
    world_ts: Transform,
    opacity: f32,
) -> Option<Shader<'a>> {
    let ts = kind.image_to_node(node_size, pixmap_size(img))?;
    let spread = if kind.repeats_image() {
        SpreadMode::Repeat
    } else {
        SpreadMode::Pad
    };
    let quality = if singular_values(world_ts.pre_concat(ts))[0] > 1.000_001 {
        FilterQuality::Nearest
    } else {
        FilterQuality::Bilinear
    };
    Some(tiny_skia::Pattern::new(
        img.as_ref(),
        spread,
        quality,
        opacity,
        ts,
    ))
}

/// Where a paint image is read within each canvas pixel.
const MINIFIED_TAPS: [(f64, f64); 4] = [
    (0.375, 0.125),
    (0.875, 0.375),
    (0.125, 0.625),
    (0.625, 0.875),
];

fn texel_index(position: f64, len: usize, is_repeated: bool) -> usize {
    let (index, len) = (position.floor() as i64, len as i64);
    let wrapped = if is_repeated {
        index.rem_euclid(len)
    } else {
        index.clamp(0, len - 1)
    };
    wrapped as usize
}

/// Averages the four taps of each pixel of `out`, whose top left corner is canvas pixel `origin`.
fn sample_minified(
    out: &mut Pixmap,
    origin: (u32, u32),
    img: &Pixmap,
    canvas_to_image: Transform,
    is_repeated: bool,
) {
    let (img_w, img_h) = (img.width() as usize, img.height() as usize);
    let texels = img.data().as_chunks::<4>().0;
    let out_w = out.width() as usize;
    let ts = canvas_to_image;
    let [sx, kx, tx, ky, sy, ty] = [ts.sx, ts.kx, ts.tx, ts.ky, ts.sy, ts.ty].map(f64::from);
    for (index, px) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let left = f64::from(origin.0) + (index % out_w) as f64;
        let top = f64::from(origin.1) + (index / out_w) as f64;
        let mut sums = [2_u16; 4];
        for (dx, dy) in MINIFIED_TAPS {
            let (x, y) = (left + dx, top + dy);
            let column = texel_index(sx * x + kx * y + tx, img_w, is_repeated);
            let row = texel_index(ky * x + sy * y + ty, img_h, is_repeated);
            for (sum, channel) in sums.iter_mut().zip(texels[row * img_w + column]) {
                *sum += u16::from(channel);
            }
        }
        *px = sums.map(|sum| (sum / 4) as u8);
    }
}

/// Fills with an image sampled as Figma does at every scale: nearest taps, averaged per canvas pixel.
fn fill_with_minified_image(
    target: &mut FillTarget<'_>,
    img: &Pixmap,
    image_to_canvas: Transform,
    is_repeated: bool,
    opacity: f32,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let Some(canvas_to_image) = image_to_canvas.invert().filter(|ts| ts.is_finite()) else {
        return Ok(());
    };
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
    sample_minified(&mut scratch, (left, top), img, canvas_to_image, is_repeated);
    let shader = tiny_skia::Pattern::new(
        scratch.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Nearest,
        opacity,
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
    img: &Pixmap,
    paint: &Paint,
    opacity: f32,
    uses_four_taps: bool,
) -> DesignResult<()> {
    let node_size = [target.node_w, target.node_h];
    if uses_four_taps {
        let size = pixmap_size(img);
        let Some(ts) = paint
            .kind
            .image_to_canvas(node_size, target.transform, size)
        else {
            return Ok(());
        };
        let is_repeated = paint.kind.repeats_image();
        return fill_with_minified_image(target, img, ts, is_repeated, opacity, paint.blend_mode);
    }
    let Some(shader) = build_image_shader(img, &paint.kind, node_size, target.transform, opacity)
    else {
        return Ok(());
    };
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

/// `uses_four_taps` reads the image with four taps per canvas pixel instead of one filtered sample.
pub(crate) fn paint_fill(
    target: &mut FillTarget<'_>,
    paint: &Paint,
    node_id: &str,
    decoded_image: Option<&Pixmap>,
    uses_four_taps: bool,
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
                    rows: target.rows,
                    budget: target.budget,
                };
                return fill_with_image(
                    &mut sub_target,
                    active_img,
                    paint,
                    opacity,
                    uses_four_taps,
                );
            }
            fill_with_image(target, active_img, paint, opacity, uses_four_taps)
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
                fill_with_image(target, poster, paint, opacity, uses_four_taps)?;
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
mod tests {
    use tiny_skia::PremultipliedColorU8;

    use super::*;
    use crate::limits::RequestMemoryBudget;

    fn image(width: u32, height: u32, rgb: impl Fn(u32, u32) -> [u8; 3]) -> Pixmap {
        let mut pixmap = Pixmap::new(width, height).unwrap();
        for (index, px) in (0..).zip(pixmap.pixels_mut()) {
            let [r, g, b] = rgb(index % width, index / width);
            *px = PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap();
        }
        pixmap
    }

    fn image_kind(
        scale_mode: ImageScaleMode,
        scaling_factor: f32,
        image_transform: Option<Transform2D>,
    ) -> PaintKind {
        PaintKind::Image {
            asset_hash: String::new(),
            scale_mode,
            image_transform,
            scaling_factor,
            filters: None,
        }
    }

    fn fill() -> PaintKind {
        image_kind(ImageScaleMode::Fill, 1.0, None)
    }

    /// Fills a node that is as large as the canvas, with four taps, and checks that all memory is given back.
    fn draw(
        img: &Pixmap,
        (width, height): (u32, u32),
        paint: &Paint,
        transform: Transform,
        rows: Option<(u32, u32)>,
    ) -> Pixmap {
        let budget = RequestMemoryBudget::default();
        let (node_w, node_h) = (width as f32, height as f32);
        let mut pixmap = Pixmap::new(width, height).unwrap();
        let area = Rect::from_xywh(0.0, 0.0, node_w, node_h).unwrap();
        let mut target = FillTarget {
            pixmap: &mut pixmap,
            path: &PathBuilder::from_rect(area),
            fill_rule: FillRule::Winding,
            transform,
            node_w,
            node_h,
            clip_mask: None,
            rows,
            budget: &budget,
        };
        let mut diagnostics = Vec::new();
        paint_fill(&mut target, paint, "n1", Some(img), true, &mut diagnostics).unwrap();
        assert_eq!(budget.current_bytes(), 0);
        pixmap
    }

    fn draw_kind(img: &Pixmap, size: (u32, u32), kind: PaintKind) -> Vec<[u8; 4]> {
        let paint = Paint {
            kind,
            ..Paint::default()
        };
        let out = draw(img, size, &paint, Transform::identity(), None);
        out.data().as_chunks::<4>().0.to_vec()
    }

    #[test]
    fn an_eightfold_reduction_averages_exactly_the_four_taps() {
        // Pixel 0 reads texels (3,1) (7,3) (1,5) (5,7); pixel 1 reads the same ones 8 to the right.
        let img = image(16, 8, |x, y| {
            let blue = match (x, y) {
                (3, 1) | (7, 3) => 200,
                (9, 5) => 3,
                _ => 0,
            };
            [x as u8 * 10, y as u8 * 10, blue]
        });
        let expected = [[40, 40, 100, 255], [120, 40, 1, 255]];
        assert_eq!(draw_kind(&img, (2, 1), fill()), expected);
        let poster = PaintKind::Video {
            video_hash: String::new(),
            poster_hash: Some(String::new()),
        };
        assert_eq!(draw_kind(&img, (2, 1), poster), expected);
    }

    #[test]
    fn taps_average_across_texel_edges_of_enlarged_images_and_copy_at_own_size() {
        // At 1.5x the texel edge halves pixel 1: two taps read each side.
        let img = image(2, 2, |x, _| [x as u8 * 200, 0, 0]);
        let row = [[0, 0, 0, 255], [100, 0, 0, 255], [200, 0, 0, 255]];
        assert_eq!(draw_kind(&img, (3, 3), fill()), row.repeat(3));
        assert_eq!(draw_kind(&img, (2, 2), fill()), [row[0], row[2]].repeat(2));
    }

    #[test]
    fn taps_repeat_tiles_and_extend_the_edges_of_other_images() {
        for (position, padded, repeated) in [(-4.25, 0, 3), (-0.5, 0, 3), (3.9, 3, 3), (5.2, 3, 1)]
        {
            assert_eq!(texel_index(position, 4, false), padded, "{position}");
            assert_eq!(texel_index(position, 4, true), repeated, "{position}");
        }

        let img = image(4, 4, |x, _| [x as u8 * 40, 0, 0]);
        let reds = |size, kind| -> Vec<u8> {
            let out = draw_kind(&img, size, kind);
            out.iter().map(|px| px[0]).collect()
        };
        let tile = image_kind(ImageScaleMode::Tile, 0.25, None);
        assert_eq!(reds((2, 1), tile), [60, 60]);
        let mut left_half = Transform2D::identity();
        left_half.m00 = 2.0;
        let crop = image_kind(ImageScaleMode::Crop, 1.0, Some(left_half));
        assert_eq!(reds((2, 1), crop), [60, 120]);
        let fit = image_kind(ImageScaleMode::Fit, 1.0, None);
        assert_eq!(reds((1, 1), fit), [60]);
    }

    #[test]
    fn minified_fills_keep_rows_opacity_and_custom_blending() {
        let img = image(16, 128, |x, y| [x as u8 * 8, y as u8, 90]);
        let mut paint = Paint {
            kind: fill(),
            ..Paint::default()
        };
        let identity = Transform::identity();
        let whole = draw(&img, (2, 16), &paint, identity, None);
        let band = draw(&img, (2, 16), &paint, identity, Some((6, 10)));
        assert_eq!(whole.data()[6 * 8..10 * 8], band.data()[6 * 8..10 * 8]);

        paint.blend_mode = BlendMode::LinearDodge;
        let blended = draw(&img, (2, 16), &paint, identity, None);
        for (a, b) in whole.data().iter().zip(blended.data()) {
            assert!(a.abs_diff(*b) <= 1, "{a} {b}");
        }

        paint.blend_mode = BlendMode::Normal;
        paint.opacity = 0.5;
        let faint = draw(&img, (2, 16), &paint, identity, None);
        assert!(
            faint
                .pixels()
                .iter()
                .all(|px| (127..=128).contains(&px.alpha()))
        );
    }

    #[test]
    fn a_flattened_image_paints_nothing() {
        let img = image(4, 4, |_, _| [255; 3]);
        let paint = Paint {
            kind: fill(),
            ..Paint::default()
        };
        let out = draw(&img, (2, 2), &paint, Transform::from_scale(0.0, 1.0), None);
        assert!(out.data().iter().all(|&v| v == 0));
    }

    #[test]
    fn the_shorter_axis_decides_minification_and_the_longer_one_coverage() {
        let stretch = || image_kind(ImageScaleMode::Crop, 1.0, None);
        let video = || PaintKind::Video {
            video_hash: String::new(),
            poster_hash: None,
        };
        let tile = || image_kind(ImageScaleMode::Tile, 0.5, None);
        for (name, kind, node_size, scale, is_minified, covers) in [
            ("own size", fill(), [8.0, 8.0], 1.0, false, true),
            ("doubled canvas", fill(), [8.0, 8.0], 2.0, false, false),
            ("halved", fill(), [8.0, 8.0], 0.5, true, true),
            ("uneven", stretch(), [16.0, 4.0], 1.0, true, false),
            ("poster", video(), [4.0, 4.0], 1.0, true, true),
            ("tile", tile(), [8.0, 8.0], 1.0, true, false),
            ("solid", PaintKind::default(), [4.0, 4.0], 1.0, false, false),
        ] {
            let canvas = Transform::from_scale(scale, scale);
            let size = [8.0, 8.0];
            let minified = kind.is_minified(node_size, canvas, size);
            let covered = kind.thumbnail_covers(node_size, canvas, size);
            assert_eq!((minified, covered), (is_minified, covers), "{name}");
        }
    }
}
