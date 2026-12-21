use std::collections::BTreeSet;

use tiny_skia::{Mask, Pixmap, Point, PremultipliedColorU8, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, NodeId, OccurrenceId, ResolvedRenderBackend,
    ResolvedView,
};
use crate::layout::ResolvedOccurrence;
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS, RequestMemoryBudget};

use super::halo::compute_supersample_halo_pad;
use super::surface::{alloc_budgeted_pixmap, compute_surface_size, finalize_raster_output};
use super::transforms::subtree_has_unbounded_ink;
use super::{
    RasterOptions, RasterOutput, Rasterizer, RenderSession, paint, push_diagnostic_dedup_into,
};

const SS_BAND_CAP_BYTES: usize = 6 * 1024 * 1024;
const SS_MIN_BAND_H: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SupersamplePlan {
    Inactive,
    EdgeLimitFallback {
        ss_w: u32,
        max_edge: u32,
    },
    BudgetFallback {
        available_bytes: usize,
        required_bytes: usize,
    },
    Active {
        ss_w: u32,
        scratch_h: u32,
        band_h: u32,
        pad: u32,
        multi_band: bool,
    },
}

pub(super) fn plan_banded_supersample(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    roots: Option<&[(OccurrenceId, NodeId)]>,
    budget: &RequestMemoryBudget,
    px_w: u32,
    px_h: u32,
    scale: f32,
) -> SupersamplePlan {
    if !scale.is_finite() || scale <= 0.0 || scale > 2.0 || px_w == 0 || px_h == 0 {
        return SupersamplePlan::Inactive;
    }
    let ss_w = px_w.saturating_mul(2);
    if ss_w > MAX_RENDER_EDGE {
        return SupersamplePlan::EdgeLimitFallback {
            ss_w,
            max_edge: MAX_RENDER_EDGE,
        };
    }
    let pad = compute_supersample_halo_pad(doc, resolved, roots, scale);
    let row_bytes = (ss_w as usize).saturating_mul(4);
    let min_ss_h = pad
        .saturating_mul(2)
        .saturating_add(SS_MIN_BAND_H)
        .saturating_mul(2);
    let canvas_bytes = (px_w as usize)
        .saturating_mul(px_h as usize)
        .saturating_mul(4);
    let min_band_bytes = row_bytes.saturating_mul(min_ss_h as usize);
    let proportional_cap = (canvas_bytes / 2)
        .max(min_band_bytes.saturating_mul(2))
        .max(256 * 1024);
    let available = budget.remaining_bytes() / 2;
    let cap = SS_BAND_CAP_BYTES.min(proportional_cap).min(available);
    let max_ss_h = (cap / row_bytes)
        .min((MAX_RENDER_PIXELS / u64::from(ss_w)) as usize)
        .min(MAX_RENDER_EDGE as usize) as u32;

    if let Some(full_ss_h) = px_h.checked_mul(2)
        && full_ss_h <= max_ss_h
    {
        return SupersamplePlan::Active {
            ss_w,
            scratch_h: full_ss_h,
            band_h: px_h,
            pad: 0,
            multi_band: false,
        };
    }

    if max_ss_h < min_ss_h {
        let needed_ss_h = px_h.saturating_mul(2).min(min_ss_h);
        let effective_avail = row_bytes.saturating_mul(max_ss_h as usize).min(available);
        return SupersamplePlan::BudgetFallback {
            available_bytes: effective_avail,
            required_bytes: row_bytes.saturating_mul(needed_ss_h as usize),
        };
    }

    let band_h = (max_ss_h / 2)
        .saturating_sub(pad.saturating_mul(2))
        .min(px_h)
        .max(SS_MIN_BAND_H);
    let scratch_h = band_h
        .saturating_add(pad.saturating_mul(2))
        .min(px_h)
        .saturating_mul(2);
    SupersamplePlan::Active {
        ss_w,
        scratch_h,
        band_h,
        pad,
        multi_band: band_h < px_h,
    }
}

pub(super) fn downsample_2x_band_into_canvas(
    band: &Pixmap,
    canvas: &mut Pixmap,
    src_y_offset_px: u32,
    dst_y0: u32,
    out_rows: u32,
) {
    let dst_w = canvas.width() as usize;
    let src_w = band.width() as usize;
    let src_start_row = (src_y_offset_px as usize).saturating_mul(2);
    let dst_start_row = dst_y0 as usize;
    let rows = out_rows as usize;
    if src_w != dst_w.saturating_mul(2)
        || src_start_row.saturating_add(rows.saturating_mul(2)) > band.height() as usize
        || dst_start_row.saturating_add(rows) > canvas.height() as usize
    {
        return;
    }
    let avg4 = |a: u8, b: u8, c: u8, d: u8| -> u8 {
        ((u16::from(a) + u16::from(b) + u16::from(c) + u16::from(d) + 2) >> 2) as u8
    };
    let src_pixels = band.pixels();
    let dst_pixels = canvas.pixels_mut();
    for dy in 0..rows {
        let s_row0 = (src_start_row + dy * 2) * src_w;
        let s_row1 = s_row0 + src_w;
        let d_row = (dst_start_row + dy) * dst_w;
        for dx in 0..dst_w {
            let sx = dx * 2;
            let (p00, p10) = (src_pixels[s_row0 + sx], src_pixels[s_row0 + sx + 1]);
            let (p01, p11) = (src_pixels[s_row1 + sx], src_pixels[s_row1 + sx + 1]);
            let a = avg4(p00.alpha(), p10.alpha(), p01.alpha(), p11.alpha());
            let r = avg4(p00.red(), p10.red(), p01.red(), p11.red()).min(a);
            let g = avg4(p00.green(), p10.green(), p01.green(), p11.green()).min(a);
            let b = avg4(p00.blue(), p10.blue(), p01.blue(), p11.blue()).min(a);
            dst_pixels[d_row + dx] = PremultipliedColorU8::from_rgba(r, g, b, a)
                .unwrap_or(PremultipliedColorU8::TRANSPARENT);
        }
    }
}

impl<'a> Rasterizer<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_surface_with_banded_supersample<F>(
        &self,
        crop_bounds: (f32, f32, f32, f32),
        background: Option<ColorRgba>,
        opts: &RasterOptions,
        roots: Option<&[(OccurrenceId, NodeId)]>,
        backend_used: ResolvedRenderBackend,
        backend_diag: Option<CapabilityDiagnostic>,
        mut render_pass: F,
    ) -> DesignResult<RasterOutput>
    where
        F: FnMut(&mut RenderSession<'_>, &mut Pixmap, Transform) -> DesignResult<()>,
    {
        let (crop_x, crop_y, base_w, base_h) = crop_bounds;
        let (px_w, px_h, scale) = compute_surface_size(base_w.max(1.0), base_h.max(1.0), opts)?;
        let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;
        let bg_skia = background.map(|bg| paint::color_to_skia(bg, 1.0));
        let clear_color = bg_skia.unwrap_or(tiny_skia::Color::TRANSPARENT);
        let base_viewport_ts = Transform::from_scale(scale, scale).pre_translate(-crop_x, -crop_y);

        let mut session = RenderSession::new(self, opts.budget.clone(), scale, base_viewport_ts);
        let plan = plan_banded_supersample(
            self.doc,
            self.resolved,
            roots,
            &opts.budget,
            px_w,
            px_h,
            scale,
        );

        let mut use_1x = false;
        match plan {
            SupersamplePlan::Active {
                ss_w,
                scratch_h,
                band_h,
                pad,
                multi_band,
            } => match alloc_budgeted_pixmap(&opts.budget, ss_w, scratch_h) {
                Ok((mut band_pixmap, band_res)) => {
                    let eff_scale = scale * 2.0;
                    let ss_base_ts =
                        Transform::from_scale(eff_scale, eff_scale).pre_translate(-crop_x, -crop_y);
                    session.scale = eff_scale;
                    session.band_cull_active = multi_band;
                    session.band_cull_pad_px = if multi_band { (pad as f32) * 2.0 } else { 0.0 };

                    let mut y0: u32 = 0;
                    let mut pass_limit_err: Option<(&'static str, u64, u64)> = None;
                    while y0 < px_h {
                        let y1 = y0.saturating_add(band_h).min(px_h);
                        let pad_top = if y0 == 0 { 0 } else { pad.min(y0) };
                        let src_y0 = y0 - pad_top;
                        band_pixmap.fill(clear_color);
                        let band_viewport_ts =
                            Transform::from_translate(0.0, -(src_y0 as f32) * 2.0)
                                .pre_concat(ss_base_ts);
                        session.viewport_ts = band_viewport_ts;
                        match render_pass(&mut session, &mut band_pixmap, band_viewport_ts) {
                            Ok(()) => {}
                            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                                pass_limit_err = Some((limit, actual, max));
                                break;
                            }
                            Err(err) => return Err(err),
                        }
                        downsample_2x_band_into_canvas(
                            &band_pixmap,
                            &mut canvas,
                            pad_top,
                            y0,
                            y1 - y0,
                        );
                        y0 = y1;
                    }

                    drop(band_pixmap);
                    drop(band_res);
                    if let Some((limit, actual, max)) = pass_limit_err {
                        canvas.fill(clear_color);
                        session =
                            RenderSession::new(self, opts.budget.clone(), scale, base_viewport_ts);
                        session.push_diagnostic_dedup(CapabilityDiagnostic {
                            code: "SupersampleBudgetFallback".to_owned(),
                            node_id: None,
                            message: format!(
                                "2x supersample pass exceeded {limit} ({actual} > {max}); falling back to 1x rendering"
                            ),
                        });
                        use_1x = true;
                    } else if multi_band {
                        let raw_diags = std::mem::take(&mut session.diagnostics);
                        for diag in raw_diags {
                            session.push_diagnostic_dedup(diag);
                        }
                    }
                }
                Err(DesignError::LimitExceeded { .. }) => {
                    session.push_diagnostic_dedup(CapabilityDiagnostic {
                        code: "SupersampleBudgetFallback".to_owned(),
                        node_id: None,
                        message: format!(
                            "insufficient memory budget for 2x supersample band ({ss_w}x{scratch_h}); falling back to 1x rendering"
                        ),
                    });
                    use_1x = true;
                }
                Err(err) => return Err(err),
            },
            SupersamplePlan::EdgeLimitFallback { ss_w, max_edge } => {
                session.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "SupersampleEdgeLimitFallback".to_owned(),
                    node_id: None,
                    message: format!(
                        "2x supersample width ({ss_w}px) exceeds MAX_RENDER_EDGE ({max_edge}px); falling back to 1x rendering"
                    ),
                });
                use_1x = true;
            }
            SupersamplePlan::BudgetFallback {
                available_bytes,
                required_bytes,
            } => {
                session.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "SupersampleBudgetFallback".to_owned(),
                    node_id: None,
                    message: format!(
                        "available supersample budget ({available_bytes} bytes) below minimum 2x band requirement ({required_bytes} bytes); falling back to 1x rendering"
                    ),
                });
                use_1x = true;
            }
            SupersamplePlan::Inactive => {
                use_1x = true;
            }
        }

        if use_1x {
            if let Some(bg) = bg_skia {
                canvas.fill(bg);
            }
            session.scale = scale;
            session.viewport_ts = base_viewport_ts;
            session.band_cull_active = false;
            session.band_cull_pad_px = 0.0;
            render_pass(&mut session, &mut canvas, base_viewport_ts)?;
        }

        let mut diagnostics = std::mem::take(&mut session.diagnostics);
        drop(session);
        if let Some(diag) = backend_diag {
            push_diagnostic_dedup_into(&mut diagnostics, diag);
        }

        finalize_raster_output(
            canvas,
            canvas_res,
            scale,
            diagnostics,
            backend_used,
            &opts.budget,
        )
    }
}

impl<'a> RenderSession<'a> {
    pub(super) fn should_cull_occurrence_for_band(
        &self,
        occ: &ResolvedOccurrence<'_>,
        override_world_ts: Option<Transform>,
        clip_mask: Option<&Mask>,
        target_height: u32,
    ) -> bool {
        if !self.band_cull_active || override_world_ts.is_some() || clip_mask.is_some() {
            return false;
        }
        let Some(bx) = self.rasterizer.resolved.layout.get(&occ.occ_id) else {
            return false;
        };
        if !bx.render_x.is_finite()
            || !bx.render_y.is_finite()
            || !bx.render_width.is_finite()
            || !bx.render_height.is_finite()
            || (bx.render_width <= 0.0 && bx.render_height <= 0.0)
        {
            return false;
        }
        let mut visited = BTreeSet::new();
        if subtree_has_unbounded_ink(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ,
            &mut visited,
        ) {
            return false;
        }
        let corners = [
            Point::from_xy(bx.render_x, bx.render_y),
            Point::from_xy(bx.render_x + bx.render_width, bx.render_y),
            Point::from_xy(
                bx.render_x + bx.render_width,
                bx.render_y + bx.render_height,
            ),
            Point::from_xy(bx.render_x, bx.render_y + bx.render_height),
        ];
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for mut pt in corners {
            self.viewport_ts.map_point(&mut pt);
            if !pt.y.is_finite() {
                return false;
            }
            min_y = min_y.min(pt.y);
            max_y = max_y.max(pt.y);
        }
        let pad_px = (64.0 * self.scale).max(self.band_cull_pad_px);
        if !pad_px.is_finite() {
            return false;
        }
        (max_y + pad_px) < 0.0 || (min_y - pad_px) > target_height as f32
    }
}

#[cfg(test)]
#[path = "supersample_tests.rs"]
mod tests;
