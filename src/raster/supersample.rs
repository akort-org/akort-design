use tiny_skia::{Pixmap, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, NodeId, OccurrenceId, ResolvedRenderBackend,
    ResolvedView, cpu_approximation_diag, extend_diagnostics_dedup,
};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS, RequestMemoryBudget};

use super::coverage::Passes;
use super::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use super::display_list::DisplayList;
use super::exact::image_levels::ImageSampling;
use super::exact::{PASS_BLEND_STEPS, PASS_COUNT, blend_pass, pass_store_table};
use super::halo::compute_supersample_halo_pad;
use super::paint::fill_background;
use super::surface::{alloc_budgeted_pixmap, compute_surface_size, finalize_raster_output};
use super::{FigmaRounding, RasterOptions, RasterOutput, Rasterizer};

const SS_BASE_BAND_CAP_BYTES: usize = 6 * 1024 * 1024;
const SS_MIN_BAND_CAP_BYTES: usize = 256 * 1024;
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
    let available = budget.remaining_bytes() / 2;
    // Twice the minimum band keeps a large halo from redrawing most rows many times over.
    let cap = (canvas_bytes / 2)
        .clamp(SS_MIN_BAND_CAP_BYTES, SS_BASE_BAND_CAP_BYTES)
        .max(min_band_bytes.saturating_mul(2))
        .min(available);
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

/// The passes in the order in which S4 blends them, each with its weight.
const PASSES_IN_ORDER: [(usize, u8); PASS_COUNT] = {
    let mut order = [(PASS_COUNT - 1, 255); PASS_COUNT];
    let mut at = 0;
    while at < PASS_BLEND_STEPS.len() {
        order[at + 1] = (PASS_BLEND_STEPS[at].pass, PASS_BLEND_STEPS[at].weight);
        at += 1;
    }
    order
};

/// Stores each 2x2 block as one pass (S3) and blends it with this weight onto those before it (S4).
pub(super) fn downsample_2x_band_into_canvas(
    band: &Pixmap,
    canvas: &mut Pixmap,
    [src_y_offset_px, dst_y0, out_rows]: [u32; 3],
    rounding: FigmaRounding,
    weight: u8,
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
    let table = pass_store_table(rounding);
    let src_pixels = band.data().as_chunks::<4>().0;
    let dst_pixels = canvas.data_mut().as_chunks_mut::<4>().0;
    for dy in 0..rows {
        let s_row0 = (src_start_row + dy * 2) * src_w;
        let s_row1 = s_row0 + src_w;
        let d_row = (dst_start_row + dy) * dst_w;
        for dx in 0..dst_w {
            let sx = dx * 2;
            let (p00, p10) = (src_pixels[s_row0 + sx], src_pixels[s_row0 + sx + 1]);
            let (p01, p11) = (src_pixels[s_row1 + sx], src_pixels[s_row1 + sx + 1]);
            let below = dst_pixels[d_row + dx];
            dst_pixels[d_row + dx] = std::array::from_fn(|c| {
                let sum = [p00, p10, p01, p11].map(|texel| usize::from(texel[c]));
                let pass = table[sum.into_iter().sum::<usize>()];
                blend_pass(pass, below[c], weight)
            });
        }
    }
}

fn supersample_fallback_diag(code: &str, message: String) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: code.to_owned(),
        node_id: None,
        message,
    }
}

impl<'a> Rasterizer<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_surface_with_banded_supersample(
        &self,
        crop_bounds: (f32, f32, f32, f32),
        background: Option<ColorRgba>,
        opts: &RasterOptions,
        roots: Option<&[(OccurrenceId, NodeId)]>,
        backend_used: ResolvedRenderBackend,
        backend_diag: Option<CapabilityDiagnostic>,
        record: impl FnOnce() -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)>,
    ) -> DesignResult<RasterOutput> {
        let (_, _, base_w, base_h) = crop_bounds;
        let (px_w, px_h, scale) = compute_surface_size(base_w.max(1.0), base_h.max(1.0), opts)?;
        let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;

        let (display_list, recorded_diagnostics) = record()?;
        // The list may be recorded relative to another origin than `crop_bounds`.
        let [crop_x, crop_y, ..] = display_list.crop_bounds;
        let base_viewport_ts = Transform::from_scale(scale, scale).pre_translate(-crop_x, -crop_y);
        let plan = plan_banded_supersample(
            self.doc,
            self.resolved,
            roots,
            &opts.budget,
            px_w,
            px_h,
            scale,
        );

        let mut cpu_backend = CpuTinySkiaBackend::new(self.assets, opts.budget.clone());
        cpu_backend.rounding = opts.rounding;
        let sampling = |texels_per_px| {
            ImageSampling::of_export(display_list.is_bicubic, opts.rounding, texels_per_px)
        };
        cpu_backend.sampling = sampling(2);
        let mut replay_diagnostics: Vec<CapabilityDiagnostic> = Vec::new();
        let mut fallback_diag: Option<CapabilityDiagnostic> = None;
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
                    let band_cull_pad_px = if multi_band { (pad as f32) * 2.0 } else { 0.0 };

                    let mut y0: u32 = 0;
                    let mut pass_limit_err: Option<(&'static str, u64, u64)> = None;
                    'bands: while y0 < px_h {
                        let y1 = y0.saturating_add(band_h).min(px_h);
                        let pad_top = if y0 == 0 { 0 } else { pad.min(y0) };
                        let src_y0 = y0 - pad_top;
                        let band_viewport_ts =
                            Transform::from_translate(0.0, -(src_y0 as f32) * 2.0)
                                .pre_concat(ss_base_ts);
                        let kept_rows = pad_top * 2..(pad_top + y1 - y0) * 2;
                        for (pass, weight) in PASSES_IN_ORDER {
                            fill_background(&mut band_pixmap, background);
                            let params = CpuReplayParams {
                                viewport_ts: band_viewport_ts,
                                eff_scale,
                                passes: Passes::One(pass),
                                band_cull_active: multi_band,
                                band_cull_pad_px,
                            };
                            match cpu_backend.replay_band_into_pixmap(
                                &display_list,
                                &mut band_pixmap,
                                params,
                                kept_rows.clone(),
                                &mut replay_diagnostics,
                            ) {
                                Ok(()) => {}
                                Err(DesignError::LimitExceeded { limit, actual, max }) => {
                                    pass_limit_err = Some((limit, actual, max));
                                    break 'bands;
                                }
                                Err(err) => return Err(err),
                            }
                            downsample_2x_band_into_canvas(
                                &band_pixmap,
                                &mut canvas,
                                [pad_top, y0, y1 - y0],
                                opts.rounding,
                                weight,
                            );
                        }
                        y0 = y1;
                    }

                    drop(band_pixmap);
                    drop(band_res);
                    if let Some((limit, actual, max)) = pass_limit_err {
                        fill_background(&mut canvas, background);
                        replay_diagnostics.clear();
                        // A fresh backend releases the failed pass's decoded images and stroke cache.
                        cpu_backend = CpuTinySkiaBackend::new(self.assets, opts.budget.clone());
                        cpu_backend.rounding = opts.rounding;
                        fallback_diag = Some(supersample_fallback_diag(
                            "SupersampleBudgetFallback",
                            format!(
                                "2x supersample pass exceeded {limit} ({actual} > {max}); falling back to 1x rendering"
                            ),
                        ));
                        use_1x = true;
                    }
                }
                Err(DesignError::LimitExceeded { .. }) => {
                    fallback_diag = Some(supersample_fallback_diag(
                        "SupersampleBudgetFallback",
                        format!(
                            "insufficient memory budget for 2x supersample band ({ss_w}x{scratch_h}); falling back to 1x rendering"
                        ),
                    ));
                    use_1x = true;
                }
                Err(err) => return Err(err),
            },
            SupersamplePlan::EdgeLimitFallback { ss_w, max_edge } => {
                fallback_diag = Some(supersample_fallback_diag(
                    "SupersampleEdgeLimitFallback",
                    format!(
                        "2x supersample width ({ss_w}px) exceeds MAX_RENDER_EDGE ({max_edge}px); falling back to 1x rendering"
                    ),
                ));
                use_1x = true;
            }
            SupersamplePlan::BudgetFallback {
                available_bytes,
                required_bytes,
            } => {
                fallback_diag = Some(supersample_fallback_diag(
                    "SupersampleBudgetFallback",
                    format!(
                        "available supersample budget ({available_bytes} bytes) below minimum 2x band requirement ({required_bytes} bytes); falling back to 1x rendering"
                    ),
                ));
                use_1x = true;
            }
            SupersamplePlan::Inactive => {
                use_1x = true;
            }
        }

        if use_1x {
            cpu_backend.sampling = sampling(1);
            if background.is_some() {
                fill_background(&mut canvas, background);
            }
            let params = CpuReplayParams {
                viewport_ts: base_viewport_ts,
                eff_scale: scale,
                passes: Passes::Mean,
                band_cull_active: false,
                band_cull_pad_px: 0.0,
            };
            cpu_backend.replay_into_pixmap(
                &display_list,
                &mut canvas,
                params,
                &mut replay_diagnostics,
            )?;
        }

        // Release IR and decoded-image reservations before PNG encoding charges the same budget.
        drop(display_list);
        drop(cpu_backend);

        let mut diagnostics = recorded_diagnostics;
        let replayed = fallback_diag.into_iter().chain(replay_diagnostics);
        let about_backend = backend_diag.into_iter().chain([cpu_approximation_diag()]);
        extend_diagnostics_dedup(&mut diagnostics, replayed.chain(about_backend));

        finalize_raster_output(
            canvas,
            canvas_res,
            opts.rounding,
            scale,
            diagnostics,
            backend_used,
            &opts.budget,
        )
    }
}

#[cfg(test)]
#[path = "supersample_tests.rs"]
mod tests;
