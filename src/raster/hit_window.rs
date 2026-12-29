//! The part of the canvas that a probe has to draw for one pixel to come out as in the whole picture.

use std::ops::Range;

use tiny_skia::Transform;

use super::{HitGrid, UnprovenReason};
use crate::ir::{BlurKernel, StrokeAlign, Transform2D};
use crate::limits::{MAX_CPU_RENDER_PIXELS, MAX_RENDER_EDGE};
use crate::raster::display_list::{DisplayList, EffectSource, PaintCmd};
use crate::raster::effects::{layer_blur_px, progressive_blur_px};
use crate::raster::layer_bounds::Extent;
use crate::raster::shadow_box::source_box;
use crate::raster::transforms::skia_to_transform2d;

/// A box of 2x texels on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProbeWindow {
    pub(super) origin: [u32; 2],
    pub(super) size: [u32; 2],
}

impl ProbeWindow {
    /// The texels of the pixel and those at most `reach` away on each axis, cut to the canvas.
    fn around(grid: HitGrid, reach: [f64; 2]) -> Self {
        let axis = |at: usize| {
            // Whole pixels, because the grids of blurs and patterns follow the pixels of the canvas.
            let pad = (reach[at] / 2.0).ceil() as u32;
            let first = grid.pixel[at].saturating_sub(pad);
            let end = (grid.pixel[at].saturating_add(1))
                .saturating_add(pad)
                .min(grid.size[at]);
            (first * 2, (end - first) * 2)
        };
        let ((x, width), (y, height)) = (axis(0), axis(1));
        Self {
            origin: [x, y],
            size: [width, height],
        }
    }
}

/// The window for the commands `range`. It may be larger than needed, never smaller.
pub(super) fn probe_window(
    dl: &DisplayList,
    range: Range<usize>,
    grid: HitGrid,
    whole_ts: Transform,
    eff_scale: f32,
) -> Result<ProbeWindow, UnprovenReason> {
    let viewport = skia_to_transform2d(whole_ts);
    let canvas = grid.size.map(|side| f64::from(side) * 2.0);
    let texels = |units: f32| match f64::from(units.abs()) * f64::from(eff_scale) {
        px if px.is_finite() => px,
        _ => 0.0,
    };
    let mut has_effect = false;
    let mut stroke = 0.0_f64;
    // The halo spans rows only, so what reaches farther along x is added.
    let (mut offset_x, mut glass_x) = (0.0_f64, 0.0_f64);
    let mut fits_uncut = true;
    for idx in range {
        match &dl.commands[idx] {
            PaintCmd::StrokeBoolean {
                bool_id,
                weight,
                align,
                ..
            } => {
                let reach = texels(*weight) + 2.0;
                stroke = stroke.max(reach);
                if *align != StrokeAlign::Outside {
                    let source = EffectSource::Boolean(*bool_id);
                    fits_uncut &= is_never_cut(dl, &source, viewport, canvas, reach);
                }
            }
            PaintCmd::InnerShadow {
                source,
                offset,
                spread,
                ..
            } => {
                has_effect = true;
                offset_x = offset_x.max(texels(offset[0]));
                fits_uncut &= is_never_cut(dl, source, viewport, canvas, texels(*spread) + 2.0);
            }
            PaintCmd::DropShadow { offset, .. } => {
                has_effect = true;
                offset_x = offset_x.max(texels(offset[0]));
            }
            PaintCmd::Glass { spec, .. } => {
                has_effect = true;
                let params = &spec.params;
                let [x, _] = params.backdrop_reach_canvas_axes(eff_scale, viewport, spec.transform);
                glass_x += if x.is_finite() { x } else { canvas[0] };
            }
            PaintCmd::BackgroundBlur { .. } | PaintCmd::ApplyNoise { .. } => has_effect = true,
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => {
                has_effect |=
                    !bg_blurs.is_empty() || has_layer_effect(dl, idx, grid.look.kernel, eff_scale);
            }
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::FillPath { .. }
            | PaintCmd::StrokePath { .. }
            | PaintCmd::FillBoolean { .. }
            | PaintCmd::DrawSvgIcon { .. }
            | PaintCmd::DrawInlineImage { .. }
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip
            | PaintCmd::PushMaskGroup { .. }
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer => {}
        }
    }
    // An effect may read the edge of a stroke, so both count.
    let halo = if has_effect {
        f64::from(grid.halo_pad) * 2.0 + 2.0
    } else {
        0.0
    };
    let window = ProbeWindow::around(grid, [halo + stroke + offset_x + glass_x, halo + stroke]);
    if !fits_uncut && window.size.map(f64::from) != canvas {
        return Err(UnprovenReason::DependsOnCanvasEdge);
    }
    Ok(window)
}

/// Whether the replay has room for `reach` texels around the shape on the whole canvas. Without it, it cuts its work area at the canvas, and what is
/// eroded there depends on how much of the canvas is drawn.
fn is_never_cut(
    dl: &DisplayList,
    source: &EffectSource,
    viewport: Transform2D,
    canvas: [f64; 2],
    reach: f64,
) -> bool {
    let on_canvas = match source_box(dl, source) {
        Extent::Known(scene) => Extent::mapped(&viewport, scene),
        other => other,
    };
    let sides = match on_canvas {
        Extent::Empty => return true,
        Extent::Unknown => canvas,
        Extent::Known([x0, y0, x1, y1]) => [
            x1.min(canvas[0]) - x0.max(0.0),
            y1.min(canvas[1]) - y0.max(0.0),
        ],
    };
    // A radius is never larger than the longer side of the canvas.
    let reach = reach.min(canvas[0].max(canvas[1])) + 2.0;
    let [width, height] = sides.map(|side| side.max(0.0) + 2.0 * reach);
    width.max(height) <= f64::from(MAX_RENDER_EDGE)
        && width * height <= MAX_CPU_RENDER_PIXELS as f64
}

/// Whether the mask whose source ends before `end` lies in a layer that the replay draws in a picture of its own.
pub(super) fn is_in_effect_layer(
    dl: &DisplayList,
    end: usize,
    kernel: BlurKernel,
    eff_scale: f32,
) -> bool {
    let mut open = Vec::new();
    for (idx, cmd) in dl.commands[..end].iter().enumerate() {
        match cmd {
            PaintCmd::PushIsolatedLayer { .. } => open.push(idx),
            PaintCmd::PopIsolatedLayer => {
                open.pop();
            }
            _ => {}
        }
    }
    open.into_iter()
        .any(|idx| has_layer_effect(dl, idx, kernel, eff_scale))
}

fn has_layer_effect(dl: &DisplayList, idx: usize, kernel: BlurKernel, eff_scale: f32) -> bool {
    let radius = match &dl.commands[idx] {
        PaintCmd::PushIsolatedLayer {
            layer_blur_radius, ..
        } => *layer_blur_radius,
        _ => None,
    };
    dl.texture_layer(idx).is_some()
        || dl
            .progressive_layer_blur(idx)
            .is_some_and(|spec| progressive_blur_px(kernel, spec, eff_scale) > 0)
        || radius.is_some_and(|r| layer_blur_px(kernel, r, eff_scale) > 0)
}
