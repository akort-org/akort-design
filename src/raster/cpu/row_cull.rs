use std::ops::Range;

use crate::error::DesignResult;
use crate::ir::{BlurKernel, Transform2D};
use crate::limits::MAX_RENDER_EDGE;
use crate::raster::display_list::{DisplayList, EffectSource, PaintCmd, ResolvedPaint};
use crate::raster::effects::{
    FADED_LAYER_PAD, bg_blur_read_reach_px, isolated_layer_blur_px, progressive_blur_px,
};
use crate::raster::layer_bounds::{Extent, Scene};
use crate::raster::outline::CanvasTransform;

use super::replay::malformed;
use super::{CpuTinySkiaBackend, ReplayView};

const AA_MARGIN_PX: f64 = 2.0;

/// Root-surface rows whose pixels can still reach the rows a banded pass keeps.
#[derive(Debug, Clone, Copy)]
pub(super) struct VisibleRows {
    top: f64,
    bottom: f64,
}

impl VisibleRows {
    /// Blurs are the only commands that read other rows, so the kept rows grow by their total reach.
    pub(super) fn for_band(
        dl: &DisplayList,
        kept: Range<u32>,
        viewport_ts: Transform2D,
        eff_scale: f32,
        kernel: BlurKernel,
    ) -> Self {
        Self::for_rows(
            dl,
            f64::from(kept.start),
            f64::from(kept.end),
            viewport_ts,
            eff_scale,
            kernel,
        )
    }

    fn for_rows(
        dl: &DisplayList,
        top: f64,
        bottom: f64,
        viewport_ts: Transform2D,
        eff_scale: f32,
        kernel: BlurKernel,
    ) -> Self {
        let behind =
            |radius: f32,
             transform: Transform2D,
             prog: Option<crate::raster::display_list::ProgressiveBlurSpec>| {
                let px = match prog {
                    Some(spec) => i64::from(progressive_blur_px(kernel, spec, eff_scale)),
                    None => {
                        bg_blur_read_reach_px(kernel, radius, eff_scale, transform).ceil() as i64
                    }
                };
                px + 1
            };
        let reach: i64 = dl
            .commands
            .iter()
            .enumerate()
            .map(|(idx, cmd)| match cmd {
                PaintCmd::BackgroundBlur { spec, .. } => {
                    behind(spec.radius, spec.transform, dl.progressive_bg_blur(idx, 0))
                }
                PaintCmd::Glass { spec, .. } => {
                    let vp = Transform2D {
                        m00: eff_scale,
                        m11: eff_scale,
                        ..Transform2D::identity()
                    };
                    spec.params
                        .backdrop_reach_canvas_axes(eff_scale, vp, spec.transform)[1]
                        .ceil() as i64
                        + 1
                }
                PaintCmd::PushIsolatedLayer {
                    layer_blur_radius,
                    bg_blurs,
                    ..
                } => {
                    let blurs: i64 = bg_blurs
                        .iter()
                        .enumerate()
                        .map(|(slot, b)| {
                            behind(b.radius, b.transform, dl.progressive_bg_blur(idx, slot))
                        })
                        .sum();
                    let layer = isolated_layer_blur_px(
                        kernel,
                        *layer_blur_radius,
                        dl.progressive_layer_blur(idx),
                        eff_scale,
                    );
                    let tex = dl
                        .texture_layer(idx)
                        .map_or(0, |spec| spec.read_reach_xy_px(viewport_ts)[1]);
                    let own = layer.saturating_add(tex);
                    blurs + if own > 0 { i64::from(own) + 1 } else { 0 }
                }
                _ => 0,
            })
            .sum();
        Self {
            top: top - reach as f64,
            bottom: bottom + reach as f64,
        }
    }

    fn miss_bounds(self, view: ReplayView, bounds: Option<[f64; 4]>, grow: f64) -> bool {
        let Some([_, min_y, _, max_y]) = bounds else {
            return false;
        };
        let surface_top = f64::from(view.roi_offset.1);
        let grow = grow + AA_MARGIN_PX;
        max_y + surface_top + grow < self.top || min_y + surface_top - grow > self.bottom
    }

    fn miss_node(
        self,
        view: ReplayView,
        rect: [f32; 4],
        place: CanvasTransform,
        grow: f64,
    ) -> bool {
        self.miss_bounds(view, place.bounds_of_rect(rect), grow)
    }

    fn miss_scene(self, view: ReplayView, rect: [f32; 4], grow: f64) -> bool {
        let bounds = CanvasTransform::scene_bounds_in_frame(
            view.canvas_viewport(),
            view.frame.texel(),
            view.page_origin,
            rect,
        );
        self.miss_bounds(view, bounds, grow)
    }
}

impl CpuTinySkiaBackend<'_> {
    /// Leaves out what a list draws above and below a picture of `height` rows at `view`.
    pub(super) fn show_rows_of(&mut self, dl: &DisplayList, view: ReplayView, height: u32) {
        let top = f64::from(view.roi_offset.1);
        self.visible_rows = Some(VisibleRows::for_rows(
            dl,
            top,
            top + f64::from(height),
            view.canvas_viewport(),
            self.eff_scale,
            self.look.kernel,
        ));
    }

    pub(super) fn draws_no_visible_row(
        &self,
        view: ReplayView,
        bounds: [f32; 4],
        place: CanvasTransform,
        grow: f64,
    ) -> bool {
        self.visible_rows
            .is_some_and(|rows| rows.miss_node(view, bounds, place, grow))
    }

    fn scene_draws_no_visible_row(&self, view: ReplayView, bounds: [f32; 4], grow: f64) -> bool {
        self.visible_rows
            .is_some_and(|rows| rows.miss_scene(view, bounds, grow))
    }

    /// Rows of the surface under `view` that must be exact; `None` when that is all of them.
    pub(super) fn surface_rows(&self, view: ReplayView, height: u32) -> Option<(u32, u32)> {
        let rows = self.visible_rows?;
        let offset = f64::from(view.roi_offset.1);
        let top = (rows.top - offset).floor().clamp(0.0, f64::from(height)) as u32;
        let bottom = (rows.bottom - offset).ceil().clamp(0.0, f64::from(height)) as u32;
        (top < bottom && bottom - top < height).then_some((top, bottom))
    }

    /// Next command to run when `idx`, or the whole group it opens, cannot touch a visible row.
    pub(super) fn index_after_hidden(
        &self,
        dl: &DisplayList,
        idx: usize,
        view: ReplayView,
    ) -> DesignResult<Option<usize>> {
        let Some(cmd) = dl.commands.get(idx).filter(|_| self.visible_rows.is_some()) else {
            return Ok(None);
        };
        let path_missed = |id, transform: &Transform2D, grow| {
            dl.path(id).is_some_and(|path| {
                self.draws_no_visible_row(view, path.bounds, view.place(*transform), grow)
            })
        };
        let opens_group = match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => {
                let hidden = !may_emit_diagnostics(cmd) && path_missed(*path, transform, 0.0);
                return Ok(hidden.then_some(idx + 1));
            }
            PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. } => {
                let scale = (self.eff_scale, self.look.kernel);
                let scene = Scene::new(dl, view.canvas_viewport(), scale, [MAX_RENDER_EDGE; 2]);
                let drawn = scene.map(|mut scene| scene.touched(cmd));
                let missed = !matches!(source, EffectSource::Boolean(_))
                    && drawn.is_some_and(|drawn| match drawn {
                        Extent::Empty | Extent::Unknown => false,
                        Extent::Known(bounds) => {
                            let bounds = bounds.map(|v| v as f32);
                            self.scene_draws_no_visible_row(view, bounds, AA_MARGIN_PX)
                        }
                    });
                return Ok(missed.then_some(idx + 1));
            }
            PaintCmd::PushClip {
                path,
                transform,
                inverted: false,
                ..
            } => path_missed(*path, transform, 0.0),
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius,
                bg_blurs,
                bounds_hint: Some(bounds),
                ..
            } if bg_blurs.is_empty() => {
                let blur_grow = isolated_layer_blur_px(
                    self.look.kernel,
                    *layer_blur_radius,
                    dl.progressive_layer_blur(idx),
                    self.eff_scale,
                );
                let tex_grow = dl
                    .texture_layer(idx)
                    .map_or(0, |spec| spec.output_reach_xy_px(view.canvas_viewport())[1]);
                let grow = blur_grow.saturating_add(tex_grow) + 2;
                self.scene_draws_no_visible_row(view, *bounds, grow as f64)
            }
            PaintCmd::PushPassThroughLayer {
                roi_scene_bounds: Some(bounds),
                ..
            } => self.scene_draws_no_visible_row(view, *bounds, f64::from(FADED_LAYER_PAD)),
            _ => false,
        };
        if !opens_group {
            return Ok(None);
        }
        let end = index_after_group(dl, idx)?;
        Ok(is_self_contained(&dl.commands[idx..end]).then_some(end))
    }
}

/// Index after the pop that matches the clip or layer pushed at `push_idx`.
pub(super) fn index_after_group(dl: &DisplayList, push_idx: usize) -> DesignResult<usize> {
    let step = |cmd: &PaintCmd| match (dl.commands.get(push_idx), cmd) {
        (Some(PaintCmd::PushClip { .. }), PaintCmd::PushClip { .. })
        | (Some(PaintCmd::PushIsolatedLayer { .. }), PaintCmd::PushIsolatedLayer { .. })
        | (Some(PaintCmd::PushPassThroughLayer { .. }), PaintCmd::PushPassThroughLayer { .. }) => 1,
        (Some(PaintCmd::PushClip { .. }), PaintCmd::PopClip)
        | (Some(PaintCmd::PushIsolatedLayer { .. }), PaintCmd::PopIsolatedLayer)
        | (Some(PaintCmd::PushPassThroughLayer { .. }), PaintCmd::PopPassThroughLayer) => -1,
        _ => 0,
    };
    let mut depth = 0_i64;
    for (idx, cmd) in dl.commands.iter().enumerate().skip(push_idx) {
        let change = step(cmd);
        depth += change;
        if change < 0 && depth == 0 {
            return Ok(idx + 1);
        }
    }
    Err(malformed(push_idx, "layer or clip push is never popped"))
}

/// Skipping is safe only when no diagnostic is lost and subtrees stay balanced.
fn is_self_contained(group: &[PaintCmd]) -> bool {
    let mut depth = 0_i64;
    for cmd in group {
        match cmd {
            PaintCmd::BeginSubtree { .. } => depth += 1,
            PaintCmd::EndSubtree => depth -= 1,
            _ if may_emit_diagnostics(cmd) => return false,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    depth == 0
}

fn may_emit_diagnostics(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::FillPath { paint, .. }
        | PaintCmd::StrokePath { paint, .. }
        | PaintCmd::FillBoolean { paint, .. }
        | PaintCmd::StrokeBoolean { paint, .. } => matches!(paint, ResolvedPaint::Image { .. }),
        PaintCmd::DrawSvgIcon { .. } | PaintCmd::DrawInlineImage { .. } => true,
        _ => false,
    }
}

#[cfg(test)]
#[path = "row_cull_tests.rs"]
mod tests;
