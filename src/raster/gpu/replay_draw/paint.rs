//! Turns a [`ResolvedPaint`] into the uniform, stops and image a cover needs, with the CPU's skip rules.

use std::sync::Arc;

use tiny_skia::{PathBuilder, Rect, Transform};

use super::DrawPaint;
use super::encode::white_uniform;
use crate::error::DesignResult;
use crate::ir::{CapabilityDiagnostic, ImageFilters, ImageScaleMode, Transform2D};
use crate::raster::display_list::{DisplayList, PathData, ResolvedPaint};
use crate::raster::gpu::images::GpuImage;
use crate::raster::gpu::pack::{
    PAINT_FLAG_IMAGE_FILTERS, PAINT_FLAG_NEAREST, PAINT_FLAG_REPEAT, PAINT_KIND_ANGULAR,
    PAINT_KIND_DIAMOND, PAINT_KIND_IMAGE, PAINT_KIND_LINEAR, PAINT_KIND_RADIAL, PaintUniform,
};
use crate::raster::gpu::replay_state::{GpuReplaySession, UploadSlice, internal};
use crate::raster::transforms::skia_to_transform2d;
use crate::raster::{push_diagnostic_dedup_into, transform2d_to_skia};

/// A paint resolved for one node; each draw adds its viewport, blend mode and mask flag.
pub(super) struct ReadyPaint {
    pub(super) uniform: PaintUniform,
    pub(super) canvas_ts: Transform2D,
    pub(super) stops: Option<UploadSlice>,
    pub(super) image: Option<Arc<GpuImage>>,
    /// Node-local area of a letterboxed image, outside of which nothing is painted.
    pub(super) fit_area: Option<PathData>,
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
            node_size: draw.node_size,
            opacity: draw.opacity.clamp(0.0, 1.0),
            ..white_uniform([1; 2])
        },
        canvas_ts: session.canvas_ts(draw.transform)?,
        stops: None,
        image: None,
        fit_area: None,
    };
    let (kind, range, transform) = match draw.paint {
        ResolvedPaint::Solid(color) => {
            paint.uniform.color = [color.r, color.g, color.b, color.a];
            return Ok(Some(paint));
        }
        ResolvedPaint::LinearGradient { stops, transform } => (PAINT_KIND_LINEAR, stops, transform),
        ResolvedPaint::RadialGradient { stops, transform } => (PAINT_KIND_RADIAL, stops, transform),
        ResolvedPaint::AngularGradient { stops, transform } => {
            (PAINT_KIND_ANGULAR, stops, transform)
        }
        ResolvedPaint::DiamondGradient { stops, transform } => {
            (PAINT_KIND_DIAMOND, stops, transform)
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
            let image = fetch_image(session, asset_hash, node_id)?;
            let mut fill = ImageFill {
                scale_mode: *scale_mode,
                image_transform: *image_transform,
                scaling_factor: image
                    .as_ref()
                    .map_or(*scaling_factor, |image| image.tile_scale(*scaling_factor)),
                filters: *filters,
            };
            if *is_video_poster {
                report_video_poster(session, node_id, image.is_some());
                fill = ImageFill::default();
            }
            return Ok(image.and_then(|image| place_image(image, fill, paint)));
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
    let inverts = packed.len() > 1 && matches!(kind, PAINT_KIND_LINEAR | PAINT_KIND_RADIAL);
    if packed.is_empty() || (inverts && transform2d_to_skia(*transform).invert().is_none()) {
        return Ok(None);
    }
    let Some(inverse) = transform2d_to_skia(paint.canvas_ts).invert() else {
        return Ok(None);
    };
    paint.stops = Some(session.upload_stops(packed)?);
    paint.uniform.paint_kind = kind;
    paint.uniform.stop_count = range.len;
    paint.uniform.inv_ts = skia_to_transform2d(inverse);
    paint.uniform.paint_ts = *transform;
    Ok(Some(paint))
}

/// Most storage reads of one WGSL `sample_stops` call: both end tests, a probe per halving of `stop_count - 1`, two positions and two colors; a lone stop needs only the colors.
pub(super) fn gradient_stop_reads(stop_count: u32) -> u64 {
    match stop_count {
        0 => 0,
        1 => 2,
        _ => {
            let probes = u64::from(stop_count - 1).next_power_of_two().ilog2();
            6 + u64::from(probes)
        }
    }
}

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

/// Unit node box to unit image UV, then image pixels to node-local units, as in the CPU's `build_image_shader`.
pub(super) fn image_placement(
    fill: &ImageFill,
    [node_w, node_h]: [f32; 2],
    [image_w, image_h]: [f32; 2],
) -> (Transform2D, Transform) {
    let (across, down) = (node_w / image_w, node_h / image_h);
    let (scale, centered) = match fill.scale_mode {
        ImageScaleMode::Fill => (across.max(down), true),
        ImageScaleMode::Fit => (across.min(down), true),
        ImageScaleMode::Tile => {
            let valid = fill.scaling_factor.is_finite() && fill.scaling_factor > 0.0;
            (if valid { fill.scaling_factor } else { 1.0 }, false)
        }
        ImageScaleMode::Crop => {
            let crop = fill.image_transform.and_then(|uv| {
                let inverse = transform2d_to_skia(uv).invert()?;
                inverse.is_finite().then_some((uv, inverse))
            });
            let (uv, inverse) = crop.unwrap_or((Transform2D::identity(), Transform::identity()));
            let to_local = Transform::from_scale(node_w, node_h)
                .pre_concat(inverse)
                .pre_concat(Transform::from_scale(1.0 / image_w, 1.0 / image_h));
            return (uv, to_local);
        }
    };
    let (drawn_w, drawn_h) = (image_w * scale, image_h * scale);
    let (tx, ty) = if centered {
        ((node_w - drawn_w) * 0.5, (node_h - drawn_h) * 0.5)
    } else {
        (0.0, 0.0)
    };
    let uv = Transform2D {
        m00: node_w / drawn_w,
        m01: 0.0,
        m02: -tx / drawn_w,
        m10: 0.0,
        m11: node_h / drawn_h,
        m12: -ty / drawn_h,
    };
    (uv, Transform::from_row(scale, 0.0, 0.0, scale, tx, ty))
}

/// The CPU samples nearest when it magnifies along every axis or only translates.
pub(super) fn samples_nearest(image_to_canvas: Transform) -> bool {
    let ts = image_to_canvas;
    let squares = ts.sx * ts.sx + ts.kx * ts.kx + ts.ky * ts.ky + ts.sy * ts.sy;
    let det = (ts.sx * ts.sy - ts.kx * ts.ky).abs();
    let spread = (squares * squares - 4.0 * det * det).max(0.0).sqrt();
    let longest = ((squares + spread) * 0.5).sqrt();
    let shortest = if longest > 0.0 { det / longest } else { 0.0 };
    shortest > 1.000_001 || ts.is_identity() || ts.is_translate()
}

fn place_image(image: Arc<GpuImage>, fill: ImageFill, mut paint: ReadyPaint) -> Option<ReadyPaint> {
    let (width, height) = image.size();
    let image_size = [width as f32, height as f32];
    let node_size = paint.uniform.node_size.map(|side| side.max(1e-4));
    let (uv, to_local) = image_placement(&fill, node_size, image_size);
    let canvas = transform2d_to_skia(paint.canvas_ts);
    let to_canvas = canvas.pre_concat(to_local);
    if !to_canvas.invert()?.is_finite() {
        return None;
    }
    if fill.scale_mode == ImageScaleMode::Fit {
        let [w, h] = image_size.map(|side| side * to_local.sx);
        let area = Rect::from_xywh(to_local.tx, to_local.ty, w, h)?;
        paint.fit_area = Some(rect_path(area));
    }
    let uniform = &mut paint.uniform;
    uniform.paint_kind = PAINT_KIND_IMAGE;
    uniform.inv_ts = skia_to_transform2d(canvas.invert()?);
    uniform.paint_ts = uv;
    uniform.image_size = image_size;
    if fill.scale_mode == ImageScaleMode::Tile {
        uniform.flags |= PAINT_FLAG_REPEAT;
    }
    if samples_nearest(to_canvas) {
        uniform.flags |= PAINT_FLAG_NEAREST;
    }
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
