//! Turns a [`ResolvedPaint`] into the uniform, gradient table and image a cover needs, with the CPU's skip rules.

use std::sync::Arc;

use tiny_skia::{PathBuilder, Rect};

use super::DrawPaint;
use super::encode::white_uniform;
use crate::error::DesignResult;
use crate::ir::{CapabilityDiagnostic, FigmaRounding};
use crate::raster::cpu::{CpuTinySkiaBackend, ImagePaint, PlacedImage};
use crate::raster::display_list::{DisplayList, PathData, ResolvedPaint};
use crate::raster::exact::gradient::{GradientShape, GradientSpace};
use crate::raster::exact::image_levels::{CardQuad, ImagePosition, ImageSpace};
use crate::raster::exact::pattern::CellSpace;
use crate::raster::exact::store;
use crate::raster::gpu::flatten::CanvasTransform;
use crate::raster::gpu::images::GpuImage;
use crate::raster::gpu::images::alpha::ImageAlpha;
use crate::raster::gpu::pack::{
    PAINT_FLAG_ADJUSTED, PAINT_FLAG_CELLS, PAINT_FLAG_CUBIC, PAINT_FLAG_EMPTY_OUTSIDE,
    PAINT_FLAG_HALF_FLOAT, PAINT_FLAG_NEAREST, PAINT_FLAG_PREMULTIPLIED, PAINT_FLAG_REPEAT,
    PAINT_FLAG_TEXELS, PAINT_FLAG_UPRIGHT, PAINT_KIND_ANGULAR, PAINT_KIND_DIAMOND,
    PAINT_KIND_IMAGE, PAINT_KIND_LINEAR, PAINT_KIND_RADIAL, PAINT_KIND_SOLID, PaintUniform,
};
use crate::raster::gpu::replay_state::{GpuReplaySession, UploadSlice, internal};
use crate::raster::paint::{has_no_gradient_space, unplaced_gradient_diagnostic};
use crate::raster::pattern_picture::PatternCell;
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::transforms::transform2d_to_affine;

/// A paint resolved for one node; each draw adds its viewport, blend mode and mask flag.
pub(super) struct ReadyPaint {
    pub(super) uniform: PaintUniform,
    pub(super) canvas_ts: CanvasTransform,
    pub(super) gradient: Option<UploadSlice>,
    pub(super) image: Option<Arc<GpuImage>>,
    /// For an upright image that is read texel by texel.
    pub(super) card: Option<CardQuad>,
}

impl ReadyPaint {
    /// Whether it filters an image for output pixels of 2 x 2 texels.
    pub(super) fn has_wide_pixels(&self) -> bool {
        let kernel = &self.uniform.cubic;
        kernel.is_some_and(|kernel| kernel.texels_per_px == 2)
    }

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
        let one_texel = uniform.flags & (PAINT_FLAG_NEAREST | PAINT_FLAG_TEXELS) != 0;
        uniform.opacity >= 1.0
            && match image.alpha() {
                ImageAlpha::Opaque => true,
                // A filter would mix 0 and 255.
                ImageAlpha::Binary => {
                    one_texel && uniform.cubic.is_none() && uniform.cell_texels.is_none()
                }
                ImageAlpha::Partial => false,
            }
    }
}

/// Runs a step of the CPU backend that both backends share, and keeps its diagnostics.
fn with_cpu<T>(
    session: &mut GpuReplaySession<'_>,
    step: impl Fn(&mut CpuTinySkiaBackend<'_>) -> DesignResult<T>,
) -> DesignResult<T> {
    session.with_reclaim(|s| {
        let mut cpu = CpuTinySkiaBackend::new(s.assets, s.budget.clone());
        let result = step(&mut cpu);
        for diagnostic in cpu.take_diagnostics() {
            push_diagnostic_dedup_into(s.diagnostics, diagnostic);
        }
        result
    })
}

/// Reports an image that cannot be drawn, without loading its texels.
pub(super) fn report_unusable_image(
    session: &mut GpuReplaySession<'_>,
    paint: &ResolvedPaint,
) -> DesignResult<()> {
    match paint {
        ResolvedPaint::Image { .. } => with_cpu(session, |cpu| cpu.report_unusable_image(paint)),
        _ => Ok(()),
    }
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
        card: None,
    };
    let (kind, shape, range, transform) = match draw.paint {
        ResolvedPaint::Solid(color) => {
            paint.uniform.color = [color.r, color.g, color.b, color.a];
            return Ok(Some(paint));
        }
        ResolvedPaint::Constant(color) => {
            paint.uniform.color = *color;
            paint.uniform.flags |= PAINT_FLAG_PREMULTIPLIED;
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
            is_video_poster, ..
        } => {
            let Some(image) = ImagePaint::of(draw.paint) else {
                return Ok(None);
            };
            let ready = resolve_image(session, &image, draw.node_size, paint)?;
            if *is_video_poster {
                report_video_poster(session, image.node_id, ready.is_some());
            }
            return Ok(ready);
        }
        ResolvedPaint::Pattern { cell, start } => {
            return resolve_pattern(session, (cell, *start), draw.node_size, paint);
        }
    };

    let packed = dl.stops(*range);
    if usize::try_from(range.len) != Ok(packed.len()) {
        return Err(internal(format!(
            "gradient stop range {}+{} is out of bounds",
            range.start, range.len
        )));
    }
    let canvas_ts = paint.canvas_ts.to_skia();
    if packed.is_empty() || has_no_gradient_space(shape, packed.len(), *transform, canvas_ts) {
        return Ok(None);
    }
    let (node_to_canvas, paint_ts) = (
        paint.canvas_ts.to_canvas(),
        transform2d_to_affine(*transform),
    );
    let Some(gradient) = GradientSpace::new(shape, node_to_canvas, draw.node_size, paint_ts) else {
        push_diagnostic_dedup_into(session.diagnostics, unplaced_gradient_diagnostic());
        return Ok(None);
    };
    paint.gradient = session.gradient_table(shape, packed)?;
    paint.uniform.paint_kind = kind;
    let origin = session.current_frame()?.origin;
    paint.uniform.space = gradient.space.seen_from(origin);
    paint.uniform.origin = origin;
    if session.rounding == FigmaRounding::Export {
        paint.uniform.flags |= PAINT_FLAG_HALF_FLOAT;
    }
    Ok(Some(paint))
}

/// Fetches and retains the level that the paint reads, and says where each sample finds its texel.
fn resolve_image(
    session: &mut GpuReplaySession<'_>,
    image: &ImagePaint<'_>,
    node_size: [f32; 2],
    mut paint: ReadyPaint,
) -> DesignResult<Option<ReadyPaint>> {
    let to_canvas = paint.canvas_ts.to_canvas();
    let (sampling, rounding) = (session.sampling, session.rounding);
    let placed = with_cpu(session, |cpu| {
        cpu.sampling = sampling;
        cpu.rounding = rounding;
        cpu.place_image(image, to_canvas, node_size, [0; 2])
    })?;
    let Some(PlacedImage { variant, space }) = placed else {
        return Ok(None);
    };
    let texels = session.with_reclaim(|s| {
        let (images, node_id) = (&mut *s.images, image.node_id);
        images.image(s.ctx, s.budget, s.assets, &variant, node_id, s.diagnostics)
    })?;
    let Some(texels) = texels else {
        return Ok(None);
    };
    session.retain_image(Arc::clone(&texels));
    let origin = session.current_frame()?.origin;
    paint.uniform.origin = origin;
    set_image_space(&mut paint.uniform, space.seen_from(origin));
    paint.card = space.card;
    paint.image = Some(texels);
    Ok(Some(paint))
}

/// Uploads the picture of the cell and says where each sample reads it.
fn resolve_pattern(
    session: &mut GpuReplaySession<'_>,
    (cell, start): (&PatternCell, [f64; 2]),
    node_size: [f32; 2],
    mut paint: ReadyPaint,
) -> DesignResult<Option<ReadyPaint>> {
    let (scale, rounding) = (session.eff_scale, session.rounding);
    let look = (rounding, session.look);
    let picture = session.with_reclaim(|s| cell.picture(scale, look, s.assets, s.budget))?;
    for diagnostic in picture.diagnostics {
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    }
    let node = (paint.canvas_ts.to_canvas(), node_size);
    let size = [picture.image.width(), picture.image.height()];
    let Some(space) = CellSpace::new(node, (start, cell.size), picture.scale, size) else {
        return Ok(None);
    };
    let texels =
        session.with_reclaim(|s| s.images.inline_image(s.ctx, s.budget, &picture.image))?;
    session.retain_image(Arc::clone(&texels));
    let origin = session.current_frame()?.origin;
    let space = space.seen_from(origin);
    let uniform = &mut paint.uniform;
    uniform.paint_kind = PAINT_KIND_IMAGE;
    uniform.flags |= PAINT_FLAG_TEXELS | PAINT_FLAG_CELLS;
    if rounding == FigmaRounding::Export {
        uniform.flags |= PAINT_FLAG_HALF_FLOAT;
    }
    uniform.origin = origin;
    uniform.space = space.space;
    uniform.image_size = size.map(|side| side as f32);
    uniform.cell_texels = Some(space.cell_texels);
    paint.image = Some(texels);
    Ok(Some(paint))
}

fn set_image_space(uniform: &mut PaintUniform, space: ImageSpace) {
    uniform.paint_kind = PAINT_KIND_IMAGE;
    uniform.flags |= PAINT_FLAG_TEXELS;
    uniform.image_size = space.size.map(|side| side as f32);
    if space.repeats {
        uniform.flags |= PAINT_FLAG_REPEAT;
    }
    if space.is_empty_outside {
        uniform.flags |= PAINT_FLAG_EMPTY_OUTSIDE;
    }
    match space.position {
        ImagePosition::Upright(axes) => {
            uniform.flags |= PAINT_FLAG_UPRIGHT;
            uniform.image_axes = axes;
        }
        ImagePosition::Turned(space) => uniform.space = space,
    }
    if space.cubic.is_some() {
        uniform.flags |= PAINT_FLAG_CUBIC;
        uniform.cubic = space.cubic;
        uniform.adjustments = space.adjustments;
        if space.adjustments.is_some() {
            uniform.flags |= PAINT_FLAG_ADJUSTED;
        }
    }
}

/// Loads of one WGSL `gradient_paint` call: two table entries and the noise.
pub(super) const GRADIENT_READS: u64 = 3;

/// Equivalent texel ops per active sample for `adjust.wgsl` (sRGB <-> linear Newton roots plus active stages).
pub(super) fn adjustment_ops(
    adjustments: Option<crate::raster::exact::image_levels::Adjustments>,
) -> u64 {
    let mut ops = 48_u64;
    let Some(adj) = adjustments else {
        return ops;
    };
    let [
        exposure,
        contrast,
        saturation,
        temperature,
        tint,
        highlights,
        shadows,
    ] = adj.values();
    if contrast != 0.0 || temperature != 0.0 || tint != 0.0 {
        ops += 16;
    }
    if exposure != 0.0 || highlights != 0.0 || shadows != 0.0 {
        ops += 48;
    }
    if saturation != 0.0 {
        ops += 16;
    }
    ops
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

pub(super) fn rect_path(rect: Rect) -> PathData {
    PathData::from_tiny_skia_path(&PathBuilder::from_rect(rect))
}
