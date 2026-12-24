use tiny_skia::{
    BlendMode as SkiaBlendMode, FilterQuality, Paint as SkiaPaint, Path, Pixmap, Shader,
    SpreadMode, Transform,
};

use super::{
    FillTarget, color_to_skia, composite_custom_blend, crop_to_rows, fill_mask,
    is_custom_blend_mode, map_blend_mode, placed,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, CapabilityDiagnostic, ColorRgba, FigmaRounding, GradientStop, Paint, PaintKind,
    Transform2D,
};
use crate::raster::exact::gradient::{GradientShape, GradientSpace, GradientTable, dithered_texel};
use crate::raster::exact::image_levels::{ImageSpace, stored};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::{PASS_COUNT, store};
use crate::raster::transforms::{skia_to_transform2d, transform2d_to_affine};
use crate::raster::{
    alloc_budgeted_mask, alloc_budgeted_pixmap, push_diagnostic_dedup_into, transform2d_to_skia,
};

pub fn sort_gradient_stops(stops: &[GradientStop]) -> Vec<(f32, ColorRgba)> {
    let mut sorted: Vec<(f32, ColorRgba)> = stops
        .iter()
        .map(|s| (s.position.clamp(0.0, 1.0), s.color))
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    sorted
}

/// Sorted stops of an angular gradient, whose colour runs on around the circle from the last to the first.
pub(crate) fn close_angular_stops(sorted: &mut Vec<(f32, ColorRgba)>) {
    let (Some(&first), Some(&last)) = (sorted.first(), sorted.last()) else {
        return;
    };
    if last.0 - first.0 < 1.0 {
        sorted.insert(0, (last.0 - 1.0, last.1));
        sorted.push((first.0 + 1.0, first.1));
    }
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

/// Whether tiny-skia, and with it both renderers, draws nothing for this place of a gradient.
pub(crate) fn has_no_gradient_space(
    shape: GradientShape,
    stop_count: usize,
    paint: Transform2D,
    node_to_canvas: Transform,
) -> bool {
    // A single stop is a solid colour, whatever its transform.
    let inverts = stop_count > 1 && matches!(shape, GradientShape::Linear | GradientShape::Radial);
    node_to_canvas.invert().is_none() || (inverts && transform2d_to_skia(paint).invert().is_none())
}

/// What the texels of a gradient need besides its paint.
#[derive(Clone, Copy)]
pub(crate) struct GradientSource<'a> {
    pub(crate) table: &'a GradientTable,
    /// Canvas texel at the first pixel of the target.
    pub(crate) origin: [i32; 2],
    pub(crate) rounding: FigmaRounding,
}

/// One gradient on the pixels of a target.
struct PlacedGradient<'a> {
    source: GradientSource<'a>,
    space: GradientSpace,
    opacity: f32,
    noise: &'static NoiseTile,
}

impl PlacedGradient<'_> {
    /// The stored colour at the centre of a pixel.
    fn texel(&self, [x, y]: [u32; 2]) -> [u8; 4] {
        let GradientSource {
            table,
            origin,
            rounding,
        } = self.source;
        let position = self.space.position([x as f32 + 0.5, y as f32 + 0.5]);
        // The tile wraps at a power of two, so the cast keeps the phase of negative texels.
        let texel = |axis: usize, at: u32| origin[axis].wrapping_add_unsigned(at).cast_unsigned();
        let noise = self.noise.units_at(texel(0, x), texel(1, y));
        dithered_texel(table.sample(position), self.opacity, noise, rounding)
    }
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
        if let Some(kernel) = &space.cubic {
            let load = |x: u32, y: u32| texels[y as usize * width + x as usize];
            let mut sums = [2_u16; 4];
            for pass in 0..PASS_COUNT {
                let Some(color) = space.filtered(kernel, (at, pass), load) else {
                    continue;
                };
                for (sum, channel) in sums.iter_mut().zip(color) {
                    *sum += u16::from(store(channel * opacity));
                }
            }
            *pixel = sums.map(|sum| (sum / 4) as u8);
            continue;
        }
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
    fill_with_texels(target, blend_mode, |out, [left, top], _| {
        let origin = [left, top].map(u32::cast_signed);
        sample_passes(out, origin, level, space, opacity);
        Ok(())
    })
}

/// Fills with one colour per canvas pixel, which `paint` writes for a part of the canvas.
///
/// `paint` also gets the corner of that part and the path in canvas pixels.
fn fill_with_texels(
    target: &mut FillTarget<'_>,
    blend_mode: BlendMode,
    paint: impl FnOnce(&mut Pixmap, [u32; 2], &Path) -> DesignResult<()>,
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
    let Some(device_path) = placed(target.path, target.transform, target.placement) else {
        return Ok(());
    };
    let (mut scratch, _res) = alloc_budgeted_pixmap(target.budget, rw, bottom - top)?;
    paint(&mut scratch, [left, top], &device_path)?;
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
        placement: target.placement,
        node_w: target.node_w,
        node_h: target.node_h,
        clip_mask: target.clip_mask,
        rows: target.rows,
        gradient: None,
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
        let cropped = target.rows.and_then(|(top, bottom)| {
            crop_to_rows(target.path, target.transform, target.placement, top..bottom)
        });
        let Some(path) =
            cropped.or_else(|| placed(target.path, target.transform, target.placement))
        else {
            return Ok(());
        };
        paint.shader.transform(target.transform);
        target.pixmap.fill_path(
            &path,
            &paint,
            target.fill_rule,
            Transform::identity(),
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
    let Some(path) = placed(target.path, local_ts, target.placement) else {
        return Ok(());
    };
    let mut paint = SkiaPaint {
        shader,
        blend_mode: SkiaBlendMode::SourceOver,
        anti_alias: true,
        ..SkiaPaint::default()
    };
    paint.shader.transform(local_ts);
    scratch.fill_path(&path, &paint, target.fill_rule, Transform::identity(), None);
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

/// Reported by both renderers, which then leave the paint out.
pub(crate) fn unplaced_gradient_diagnostic() -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "UnsupportedPaintDiagnostic".to_owned(),
        node_id: None,
        message: "a gradient whose place on the canvas is not finite was not drawn".to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
/// Fills with a gradient whose colour is evaluated once per canvas pixel, at its centre.
fn fill_with_gradient(
    target: &mut FillTarget<'_>,
    shape: GradientShape,
    stop_count: usize,
    paint: Transform2D,
    opacity: f32,
    blend_mode: BlendMode,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<()> {
    if stop_count == 0 || has_no_gradient_space(shape, stop_count, paint, target.transform) {
        return Ok(());
    }
    let source = target.gradient.ok_or_else(|| {
        DesignError::Internal("a gradient fill came without its colour table".to_owned())
    })?;
    let node_to_canvas = transform2d_to_affine(skia_to_transform2d(target.transform));
    let node_size = [target.node_w, target.node_h];
    let paint = transform2d_to_affine(paint);
    let Some(space) = GradientSpace::new(shape, node_to_canvas, node_size, paint) else {
        push_diagnostic_dedup_into(diagnostics, unplaced_gradient_diagnostic());
        return Ok(());
    };
    let noise = NoiseTile::get().map_err(|error| DesignError::Render(error.to_string()))?;
    let gradient = PlacedGradient {
        source,
        space,
        opacity,
        noise,
    };
    let (budget, fill_rule, placement) = (target.budget, target.fill_rule, target.placement);
    fill_with_texels(target, blend_mode, |out, [left, top], path| {
        let (width, height) = (out.width(), out.height());
        let (mut covered, _reservation) = alloc_budgeted_mask(budget, width, height)?;
        let to_part = Transform::from_translate(-(left as f32), -(top as f32));
        fill_mask(&mut covered, path, fill_rule, to_part, placement);
        let texels = out.data_mut().as_chunks_mut::<4>().0.iter_mut();
        for (index, (texel, cover)) in (0_u32..).zip(texels.zip(covered.data())) {
            if *cover > 0 {
                *texel = gradient.texel([left + index % width, top + index / width]);
            }
        }
        Ok(())
    })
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
    let mut fill_gradient =
        |target: &mut FillTarget<'_>, shape, stops: &[GradientStop], transform| {
            let blend_mode = paint.blend_mode;
            fill_with_gradient(
                target,
                shape,
                stops.len(),
                transform,
                opacity,
                blend_mode,
                diagnostics,
            )
        };
    match &paint.kind {
        PaintKind::Solid { color, .. } => {
            let shader = Shader::SolidColor(color_to_skia(*color, opacity));
            fill_path_with_shader(target, shader, paint.blend_mode)
        }
        PaintKind::GradientLinear {
            stops, transform, ..
        } => fill_gradient(target, GradientShape::Linear, stops, *transform),
        PaintKind::GradientRadial {
            stops, transform, ..
        } => fill_gradient(target, GradientShape::Radial, stops, *transform),
        PaintKind::GradientAngular {
            stops, transform, ..
        } => fill_gradient(target, GradientShape::Angular, stops, *transform),
        PaintKind::GradientDiamond {
            stops, transform, ..
        } => fill_gradient(target, GradientShape::Diamond, stops, *transform),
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
