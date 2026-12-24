//! Turns a [`ResolvedPaint`] into the uniform, gradient table and image a cover needs, with the CPU's skip rules.

use std::sync::Arc;

use kurbo::Affine;
use tiny_skia::{PathBuilder, Rect, Transform};

use super::DrawPaint;
use super::encode::white_uniform;
use crate::error::DesignResult;
use crate::ir::{CapabilityDiagnostic, FigmaRounding, ImageFilters, ImageScaleMode, Transform2D};
use crate::raster::cpu::CpuTinySkiaBackend;
use crate::raster::display_list::{DisplayList, PathData, ResolvedPaint};
use crate::raster::exact::gradient::{GradientShape, GradientSpace};
use crate::raster::exact::paint_space::NodeBox;
use crate::raster::exact::store;
use crate::raster::gpu::flatten::CanvasTransform;
use crate::raster::gpu::images::GpuImage;
use crate::raster::gpu::images::alpha::ImageAlpha;
use crate::raster::gpu::pack::{
    PAINT_FLAG_HALF_FLOAT, PAINT_FLAG_IMAGE_FILTERS, PAINT_FLAG_MINIFIED, PAINT_FLAG_NEAREST,
    PAINT_FLAG_REPEAT, PAINT_KIND_ANGULAR, PAINT_KIND_DIAMOND, PAINT_KIND_IMAGE, PAINT_KIND_LINEAR,
    PAINT_KIND_RADIAL, PAINT_KIND_SOLID, PaintUniform,
};
use crate::raster::gpu::replay_state::{GpuReplaySession, UploadSlice, internal};
use crate::raster::transforms::transform2d_to_affine;
use crate::raster::{push_diagnostic_dedup_into, transform2d_to_skia};

/// A paint resolved for one node; each draw adds its viewport, blend mode and mask flag.
pub(super) struct ReadyPaint {
    pub(super) uniform: PaintUniform,
    pub(super) canvas_ts: CanvasTransform,
    pub(super) gradient: Option<UploadSlice>,
    pub(super) image: Option<Arc<GpuImage>>,
    /// Node-local area of a letterboxed image, outside of which nothing is painted.
    pub(super) fit_area: Option<PathData>,
}

impl ReadyPaint {
    /// Whether every fragment has stored alpha 0 or 255, so that fixed-function blending is exact.
    pub(super) fn is_direct(&self) -> bool {
        let uniform = &self.uniform;
        if uniform.paint_kind == PAINT_KIND_SOLID {
            let [_, _, _, alpha] = uniform.color;
            return matches!(store(alpha * uniform.opacity), 0 | 255);
        }
        // Gradients read even when they are opaque, because dither may lower their stored alpha to 254.
        let Some(image) = &self.image else {
            return false;
        };
        let one_texel = uniform.flags & PAINT_FLAG_NEAREST != 0;
        uniform.opacity >= 1.0
            && match image.alpha() {
                ImageAlpha::Opaque => true,
                // Several texels in one fragment would mix 0 and 255.
                ImageAlpha::Binary => one_texel,
                ImageAlpha::Partial => false,
            }
    }
}

/// The image settings that place an image in its node; the default is a plain `Fill`.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ImageFill {
    pub(super) scale_mode: ImageScaleMode,
    pub(super) image_transform: Option<Transform2D>,
    pub(super) scaling_factor: f32,
    pub(super) filters: Option<ImageFilters>,
}

/// Fetches and retains an image; `None` after a diagnostic.
pub(super) fn fetch_image(
    session: &mut GpuReplaySession<'_>,
    asset_hash: &str,
    node_id: &str,
) -> DesignResult<Option<Arc<GpuImage>>> {
    let image = session.with_reclaim(|s| {
        s.images.image(
            s.ctx,
            s.budget,
            s.assets,
            asset_hash,
            node_id,
            s.diagnostics,
        )
    })?;
    if let Some(image) = &image {
        session.retain_image(Arc::clone(image));
    }
    Ok(image)
}

/// `None` when the CPU would paint nothing; image diagnostics are reported either way.
pub(super) fn resolve_paint(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    draw: &DrawPaint<'_>,
) -> DesignResult<Option<ReadyPaint>> {
    if draw.opacity <= 0.0 {
        return Ok(None);
    }
    let mut paint = ReadyPaint {
        uniform: PaintUniform {
            opacity: draw.opacity.clamp(0.0, 1.0),
            ..white_uniform([1; 2])
        },
        canvas_ts: session.canvas_ts(draw.transform)?,
        gradient: None,
        image: None,
        fit_area: None,
    };
    let (kind, shape, range, transform) = match draw.paint {
        ResolvedPaint::Solid(color) => {
            paint.uniform.color = [color.r, color.g, color.b, color.a];
            return Ok(Some(paint));
        }
        ResolvedPaint::LinearGradient { stops, transform } => {
            (PAINT_KIND_LINEAR, GradientShape::Linear, stops, transform)
        }
        ResolvedPaint::RadialGradient { stops, transform } => {
            (PAINT_KIND_RADIAL, GradientShape::Radial, stops, transform)
        }
        ResolvedPaint::AngularGradient { stops, transform } => {
            (PAINT_KIND_ANGULAR, GradientShape::Angular, stops, transform)
        }
        ResolvedPaint::DiamondGradient { stops, transform } => {
            (PAINT_KIND_DIAMOND, GradientShape::Diamond, stops, transform)
        }
        ResolvedPaint::Image {
            asset_hash,
            node_id,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
            is_video_poster,
        } => {
            let fill = if *is_video_poster {
                ImageFill::default()
            } else {
                ImageFill {
                    scale_mode: *scale_mode,
                    image_transform: *image_transform,
                    scaling_factor: *scaling_factor,
                    filters: *filters,
                }
            };
            let asset = (asset_hash.as_str(), node_id.as_str());
            return resolve_image(
                session,
                asset,
                fill,
                *is_video_poster,
                draw.node_size,
                paint,
            );
        }
    };

    let packed = dl.stops(*range);
    if usize::try_from(range.len) != Ok(packed.len()) {
        return Err(internal(format!(
            "gradient stop range {}+{} is out of bounds",
            range.start, range.len
        )));
    }
    // tiny-skia turns a single stop into a solid color before it looks at the transform.
    let inverts =
        packed.len() > 1 && matches!(shape, GradientShape::Linear | GradientShape::Radial);
    if packed.is_empty() || (inverts && transform2d_to_skia(*transform).invert().is_none()) {
        return Ok(None);
    }
    if paint.canvas_ts.to_skia().invert().is_none() {
        return Ok(None);
    }
    let (node_to_canvas, paint_ts) = (
        paint.canvas_ts.to_canvas(),
        transform2d_to_affine(*transform),
    );
    let Some(gradient) = GradientSpace::new(shape, node_to_canvas, draw.node_size, paint_ts) else {
        let diagnostic = CapabilityDiagnostic {
            code: "GpuNonFiniteUniform".to_owned(),
            node_id: None,
            message: "a gradient whose place is not finite was not drawn".to_owned(),
        };
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
        return Ok(None);
    };
    paint.gradient = session.gradient_table(packed)?;
    paint.uniform.paint_kind = kind;
    let origin = session.current_frame()?.origin;
    paint.uniform.space = gradient.space.seen_from(origin);
    paint.uniform.origin = origin;
    if session.rounding == FigmaRounding::Export {
        paint.uniform.flags |= PAINT_FLAG_HALF_FLOAT;
    }
    Ok(Some(paint))
}

/// Draws the stored thumbnail in place of its image when that covers the drawn size, and fetches only the one it draws.
fn resolve_image(
    session: &mut GpuReplaySession<'_>,
    (asset_hash, node_id): (&str, &str),
    mut fill: ImageFill,
    is_video_poster: bool,
    node_size: [f32; 2],
    paint: ReadyPaint,
) -> DesignResult<Option<ReadyPaint>> {
    let canvas = paint.canvas_ts.to_skia();
    let coverage_ts = CpuTinySkiaBackend::thumbnail_coverage_ts(canvas, session.samples_per_px);
    let node_size = node_size.map(|side| side.max(1e-4));
    let choice = if fill.scale_mode == ImageScaleMode::Tile {
        Ok(None)
    } else {
        session.with_reclaim(|s| {
            CpuTinySkiaBackend::thumbnail_choice(s.assets, s.budget, asset_hash, node_id, |size| {
                covers_drawn_size(&fill, coverage_ts, node_size, size)
            })
        })?
    };
    let (thumbnail, unusable) = match choice {
        Ok(thumbnail) => (thumbnail, None),
        Err(diagnostic) => (None, Some(diagnostic)),
    };
    let image = fetch_image(session, thumbnail.as_deref().unwrap_or(asset_hash), node_id)?;
    if is_video_poster {
        report_video_poster(session, node_id, image.is_some());
    }
    let Some(image) = image else {
        return Ok(None);
    };
    fill.scaling_factor = image.tile_scale(fill.scaling_factor);
    let (width, height) = image.size();
    let reduced = is_reduced(&fill, canvas, node_size, [width as f32, height as f32]);
    let origin = session.current_frame()?.origin;
    let ready = place_image(image, fill, node_size, origin, paint);
    if ready.is_some()
        && reduced
        && let Some(diagnostic) = unusable
    {
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    }
    Ok(ready)
}

/// Loads of one WGSL `gradient_paint` call: two table entries and the noise.
pub(super) const GRADIENT_READS: u64 = 3;

fn report_video_poster(session: &mut GpuReplaySession<'_>, node_id: &str, has_poster: bool) {
    let message = if has_poster {
        "video paint rendered via static poster fallback"
    } else {
        "video paint has no decodable poster; skipped"
    };
    let diagnostic = CapabilityDiagnostic {
        code: "UnsupportedPaintDiagnostic".to_owned(),
        node_id: Some(node_id.to_owned()),
        message: message.to_owned(),
    };
    push_diagnostic_dedup_into(session.diagnostics, diagnostic);
}

/// Unit node box to unit image UV, then image pixels to node-local units, placed as in the CPU's `build_image_shader`.
pub(super) fn image_placement(
    fill: &ImageFill,
    node_size: [f32; 2],
    image_size: [f32; 2],
) -> (Affine, Transform) {
    let [node_w, node_h] = node_size.map(f64::from);
    let [image_w, image_h] = image_size.map(f64::from);
    let (across, down) = (node_w / image_w, node_h / image_h);
    let (scale, centered) = match fill.scale_mode {
        ImageScaleMode::Fill => (across.max(down), true),
        ImageScaleMode::Fit => (across.min(down), true),
        ImageScaleMode::Tile => {
            let valid = fill.scaling_factor.is_finite() && fill.scaling_factor > 0.0;
            (
                f64::from(if valid { fill.scaling_factor } else { 1.0 }),
                false,
            )
        }
        ImageScaleMode::Crop => {
            let crop = fill.image_transform.and_then(|uv| {
                let inverse = transform2d_to_skia(uv).invert()?;
                inverse.is_finite().then_some((uv, inverse))
            });
            let (uv, inverse) = crop.unwrap_or((Transform2D::identity(), Transform::identity()));
            let [[node_w, node_h], [image_w, image_h]] = [node_size, image_size];
            let to_local = Transform::from_scale(node_w, node_h)
                .pre_concat(inverse)
                .pre_concat(Transform::from_scale(1.0 / image_w, 1.0 / image_h));
            return (transform2d_to_affine(uv), to_local);
        }
    };
    let (drawn_w, drawn_h) = (image_w * scale, image_h * scale);
    let (tx, ty) = if centered {
        ((node_w - drawn_w) * 0.5, (node_h - drawn_h) * 0.5)
    } else {
        (0.0, 0.0)
    };
    let uv = [
        node_w / drawn_w,
        0.0,
        0.0,
        node_h / drawn_h,
        -tx / drawn_w,
        -ty / drawn_h,
    ];
    let [scale, tx, ty] = [scale, tx, ty].map(|v| v as f32);
    let to_local = Transform::from_row(scale, 0.0, 0.0, scale, tx, ty);
    (Affine::new(uv), to_local)
}

/// Canvas pixels per texel along the most and the least reduced direction.
fn singular_values(ts: Transform) -> [f32; 2] {
    let squares = ts.sx * ts.sx + ts.kx * ts.kx + ts.ky * ts.ky + ts.sy * ts.sy;
    let det = (ts.sx * ts.sy - ts.kx * ts.ky).abs();
    let spread = (squares * squares - 4.0 * det * det).max(0.0).sqrt();
    let longest = ((squares + spread) * 0.5).sqrt();
    let shortest = if longest > 0.0 { det / longest } else { 0.0 };
    [shortest, longest]
}

/// The CPU samples inline images nearest when it magnifies along every axis or only translates.
pub(super) fn samples_nearest(image_to_canvas: Transform) -> bool {
    let ts = image_to_canvas;
    let [shortest, _] = singular_values(ts);
    shortest > 1.000_001 || ts.is_identity() || ts.is_translate()
}

/// Despite its name, the flag applies at every scale: Figma reads 16 nearest texels per output pixel, 4 per pixel of the 2x canvas.
const fn sampling_flag() -> u32 {
    PAINT_FLAG_MINIFIED
}

/// Canvas pixels per texel of a placed image, along its most and its least reduced direction.
fn drawn_scale(
    fill: &ImageFill,
    canvas: Transform,
    node_size: [f32; 2],
    image_size: [f32; 2],
) -> [f32; 2] {
    let (_, to_local) = image_placement(fill, node_size, image_size);
    singular_values(canvas.pre_concat(to_local))
}

/// Whether an image is drawn below its own size, where a missing thumbnail is worth a diagnostic; does not affect sampling.
fn is_reduced(
    fill: &ImageFill,
    canvas: Transform,
    node_size: [f32; 2],
    image_size: [f32; 2],
) -> bool {
    drawn_scale(fill, canvas, node_size, image_size)[0] < ImageScaleMode::MINIFIED_BELOW
}

/// Whether an image of `image_size` has at least one texel per canvas pixel in every direction; never for tiles, which are sized in source pixels.
fn covers_drawn_size(
    fill: &ImageFill,
    canvas: Transform,
    node_size: [f32; 2],
    image_size: [f32; 2],
) -> bool {
    if fill.scale_mode == ImageScaleMode::Tile {
        return false;
    }
    let [_, longest] = drawn_scale(fill, canvas, node_size, image_size);
    longest <= ImageScaleMode::THUMBNAIL_COVERS_UP_TO
}

fn place_image(
    image: Arc<GpuImage>,
    fill: ImageFill,
    node_size: [f32; 2],
    origin: [i32; 2],
    mut paint: ReadyPaint,
) -> Option<ReadyPaint> {
    let (width, height) = image.size();
    let image_size = [width as f32, height as f32];
    let (uv, to_local) = image_placement(&fill, node_size, image_size);
    let canvas = paint.canvas_ts.to_skia();
    let to_canvas = canvas.pre_concat(to_local);
    if !to_canvas.invert()?.is_finite() {
        return None;
    }
    if fill.scale_mode == ImageScaleMode::Fit {
        let [w, h] = image_size.map(|side| side * to_local.sx);
        let area = Rect::from_xywh(to_local.tx, to_local.ty, w, h)?;
        paint.fit_area = Some(rect_path(area));
    }
    canvas.invert()?;
    let node = NodeBox::new(paint.canvas_ts.to_canvas(), node_size);
    let uniform = &mut paint.uniform;
    uniform.paint_kind = PAINT_KIND_IMAGE;
    uniform.space = node.paint_space(uv).seen_from(origin);
    uniform.image_size = image_size;
    if fill.scale_mode == ImageScaleMode::Tile {
        uniform.flags |= PAINT_FLAG_REPEAT;
    }
    uniform.flags |= sampling_flag();
    if let Some(filters) = fill.filters.filter(|f| *f != ImageFilters::default()) {
        uniform.flags |= PAINT_FLAG_IMAGE_FILTERS;
        uniform.filters = filters;
    }
    paint.image = Some(image);
    Some(paint)
}

pub(super) fn rect_path(rect: Rect) -> PathData {
    PathData::from_tiny_skia_path(&PathBuilder::from_rect(rect))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::gpu::shaders::{BLEND_WGSL, PAINT_WGSL};

    /// [`is_reduced`] for a 100 px image stretched by `scale` on a canvas turned by `angle` degrees.
    fn reduced(scale: (f32, f32), angle: f32) -> bool {
        let fill = ImageFill {
            scale_mode: ImageScaleMode::Crop,
            ..ImageFill::default()
        };
        let node_size = [100.0 * scale.0, 100.0 * scale.1];
        is_reduced(&fill, Transform::from_rotate(angle), node_size, [100.0; 2])
    }

    #[test]
    fn every_scale_takes_four_taps_but_only_reduced_images_need_a_thumbnail() {
        assert_eq!(sampling_flag(), PAINT_FLAG_MINIFIED);
        for (scale, expected) in [
            ((0.4, 0.4), true),
            ((0.9, 0.9), true),
            ((0.9995, 0.9995), false),
            ((1.0, 1.0), false),
            ((1.5, 1.5), false),
            ((1.5, 0.5), true),
            ((1.5, 1.0), false),
        ] {
            assert_eq!(reduced(scale, 0.0), expected, "{scale:?}");
        }
    }

    #[test]
    fn rotation_does_not_change_whether_an_image_is_reduced() {
        for angle in [30.0, 45.0, 90.0, 200.0] {
            for (scale, expected) in [(0.4, true), (0.9, true), (1.0, false), (1.5, false)] {
                assert_eq!(reduced((scale, scale), angle), expected, "{scale} {angle}");
            }
        }
    }

    #[test]
    fn a_thumbnail_covers_from_one_texel_per_canvas_pixel() {
        let covers = |scale_mode, node: [f32; 2], image: [f32; 2]| {
            let fill = ImageFill {
                scale_mode,
                scaling_factor: 0.1,
                ..ImageFill::default()
            };
            covers_drawn_size(&fill, Transform::from_scale(2.0, 2.0), node, image)
        };
        for mode in [
            ImageScaleMode::Fill,
            ImageScaleMode::Fit,
            ImageScaleMode::Crop,
        ] {
            assert!(covers(mode, [120.0; 2], [270.0; 2]), "{mode:?}");
            assert!(covers(mode, [120.0; 2], [240.0; 2]), "{mode:?}");
            assert!(!covers(mode, [120.0; 2], [230.0; 2]), "{mode:?}");
            assert!(!covers(mode, [485.0; 2], [485.0; 2]), "{mode:?}");
        }
        assert!(!covers(ImageScaleMode::Tile, [120.0; 2], [270.0; 2]));

        // `Fill` follows the side that must grow most, `Fit` the other one.
        let (node, image) = ([120.0, 60.0], [240.0, 100.0]);
        assert!(!covers(ImageScaleMode::Fill, node, image));
        assert!(covers(ImageScaleMode::Fit, node, image));
    }

    #[test]
    fn a_1x_replay_needs_the_same_thumbnail_as_a_2x_replay() {
        for (side, expected) in [(120.0, false), (228.0, false), (240.0, true), (270.0, true)] {
            for samples_per_px in [1.0, 2.0] {
                let canvas = Transform::from_scale(samples_per_px, samples_per_px);
                let ts = CpuTinySkiaBackend::thumbnail_coverage_ts(canvas, samples_per_px);
                let covers = covers_drawn_size(&ImageFill::default(), ts, [120.0; 2], [side; 2]);
                assert_eq!(covers, expected, "{side} px at {samples_per_px}x");
            }
        }
    }

    #[test]
    fn shaders_know_the_minified_flag_and_its_taps() {
        let flag = format!("const PAINT_FLAG_MINIFIED: u32 = {PAINT_FLAG_MINIFIED}u;");
        for source in [PAINT_WGSL, BLEND_WGSL] {
            assert!(source.contains(&flag));
            for tap in [
                "-0.125, -0.375",
                "0.375, -0.125",
                "-0.375, 0.125",
                "0.125, 0.375",
            ] {
                assert!(
                    source.contains(&format!("center + vec2<f32>({tap})")),
                    "{tap}"
                );
            }
        }
    }
}
