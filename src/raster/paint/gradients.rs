use tiny_skia::{
    BlendMode as SkiaBlendMode, FilterQuality, Paint as SkiaPaint, Pixmap, Rect, Shader,
    SpreadMode, Transform,
};

use super::{FillTarget, straight_bytes};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, CapabilityDiagnostic, ColorRgba, FigmaRounding, GradientStop, Paint, PaintKind,
    Transform2D,
};
use crate::raster::exact::gradient::{GradientShape, GradientSpace, GradientTable, dithered_texel};
use crate::raster::exact::image_levels::{ImageSpace, stored};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::{SAMPLE_OFFSETS_SIXTEENTHS, store};
use crate::raster::transforms::transform2d_to_affine;
use crate::raster::{alloc_budgeted_pixmap, push_diagnostic_dedup_into, transform2d_to_skia};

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
    pub(crate) rounding: FigmaRounding,
}

/// One gradient on the pixels of a target.
struct PlacedGradient<'a> {
    source: GradientSource<'a>,
    space: GradientSpace,
    /// Canvas texel at the first pixel of the target.
    origin: [i32; 2],
    opacity: f32,
    noise: &'static NoiseTile,
}

impl PlacedGradient<'_> {
    /// The stored colour at the sample of a pass.
    fn texel(&self, [x, y]: [u32; 2], pass: usize) -> [u8; 4] {
        let GradientSource { table, rounding } = self.source;
        let [across, down] = SAMPLE_OFFSETS_SIXTEENTHS[pass].map(|part| f32::from(part) / 16.0);
        let position = self.space.position([x as f32 + across, y as f32 + down]);
        // The tile wraps at a power of two, so the cast keeps the phase of negative texels.
        let texel =
            |axis: usize, at: u32| self.origin[axis].wrapping_add_unsigned(at).cast_unsigned();
        let noise = self.noise.units_at(texel(0, x), texel(1, y));
        dithered_texel(table.sample(position), self.opacity, noise, rounding)
    }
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

/// What an image stores for the sample of a pass in a pixel; `None` beside the image.
fn image_texel(
    texels: &[[u8; 4]],
    space: &ImageSpace,
    opacity: f32,
    (at, pass): ([i32; 2], usize),
) -> Option<[u8; 4]> {
    let load = |x: u32, y: u32| texels[y as usize * space.size[0] as usize + x as usize];
    if let Some(kernel) = &space.cubic {
        let color = space.filtered(kernel, (at, pass), load)?;
        return Some(color.map(|channel| store(channel * opacity)));
    }
    let [x, y] = space.texel(at, pass)?;
    Some(stored(load(x, y), opacity))
}

fn fill_with_placed_image(
    target: &mut FillTarget<'_>,
    level: &Pixmap,
    space: &ImageSpace,
    opacity: f32,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let texels = level.data().as_chunks::<4>().0;
    let passes = target.passes;
    let texel = |at: [u32; 2]| {
        let at = at.map(u32::cast_signed);
        passes.mean(|pass| image_texel(texels, space, opacity, (at, pass)).unwrap_or_default())
    };
    let has_wide_pixels = (space.cubic.as_ref()).is_some_and(|kernel| kernel.texels_per_px == 2);
    if !(target.is_sharp_rect && has_wide_pixels) {
        return target.fill_with(blend_mode, |at| Some(texel(at)));
    }
    // Figma takes the coverage where it takes the colour: once per pass and output pixel. That point lies half a texel beside the sample of each of its four texels.
    let place = target.shape.place;
    for part in [[0, 0], [1, 0], [0, 1], [1, 1]] {
        target.shape.place = place.moved(part.map(|half| f64::from(half) - 0.5));
        target.fill_with(blend_mode, |at| {
            let is_in_part = (0..2).all(|axis: usize| {
                let canvas = place.origin()[axis].wrapping_add_unsigned(at[axis]);
                canvas & 1 == part[axis]
            });
            is_in_part.then(|| texel(at))
        })?;
    }
    target.shape.place = place;
    Ok(())
}

/// Stretches pixels of the scene itself over the node, with one filtered colour per canvas pixel.
fn fill_with_inline_image(
    target: &mut FillTarget<'_>,
    pixels: &Pixmap,
    opacity: f32,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let [width, height] = target.size();
    let (mut scratch, _res) = alloc_budgeted_pixmap(target.budget, width, height)?;
    let mut paint = SkiaPaint {
        shader: build_inline_shader(pixels, target.node_size, target.transform, opacity),
        blend_mode: SkiaBlendMode::Source,
        anti_alias: false,
        ..SkiaPaint::default()
    };
    paint.shader.transform(target.transform);
    if let Some(all) = Rect::from_xywh(0.0, 0.0, width as f32, height as f32) {
        scratch.fill_rect(all, &paint, Transform::identity(), None);
    }
    let texels = scratch.data().as_chunks::<4>().0;
    target.fill_with(blend_mode, |[x, y]| {
        Some(texels[y as usize * width as usize + x as usize])
    })
}

fn fill_with_image(
    target: &mut FillTarget<'_>,
    image: PaintImage<'_>,
    paint: &Paint,
    opacity: f32,
) -> DesignResult<()> {
    match image {
        PaintImage::Placed(level, space) => {
            fill_with_placed_image(target, level, space, opacity, paint.blend_mode)
        }
        PaintImage::Inline(pixels) => {
            fill_with_inline_image(target, pixels, opacity, paint.blend_mode)
        }
    }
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
/// Fills with a gradient whose colour is evaluated at every sample.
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
    let (place, paint) = (target.shape.place, transform2d_to_affine(paint));
    let Some(space) = GradientSpace::new(shape, place.to_canvas(), target.node_size, paint) else {
        push_diagnostic_dedup_into(diagnostics, unplaced_gradient_diagnostic());
        return Ok(());
    };
    let gradient = PlacedGradient {
        source,
        space: space.seen_from(place.origin()),
        origin: place.origin(),
        opacity,
        noise: NoiseTile::get().map_err(|error| DesignError::Render(error.to_string()))?,
    };
    let passes = target.passes;
    target.fill_with(blend_mode, |at| {
        Some(passes.mean(|pass| gradient.texel(at, pass)))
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
            target.fill_solid(paint.blend_mode, straight_bytes(*color, opacity))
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
