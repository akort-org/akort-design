use tiny_skia::{Pixmap, Transform};

use crate::error::{DesignError, DesignResult};
#[cfg(test)]
use crate::ir::{AkDesignDocument, NodeId, OccurrenceId, ResolvedView};
use crate::ir::{
    CapabilityDiagnostic, ColorRgba, ResolvedRenderBackend, cpu_approximation_diag,
    extend_diagnostics_dedup,
};
use crate::limits::{MAX_CPU_RENDER_PIXELS, MAX_RENDER_EDGE, RequestMemoryBudget};
use crate::traits::AssetLookup;

#[cfg(test)]
use super::BlurKernel;
use super::coverage::Passes;
use super::cpu::{CpuReplayParams, CpuTinySkiaBackend, TextureSourceMemo};
use super::display_list::{DisplayList, PaintCmd};
use super::exact::image_levels::ImageSampling;
use super::exact::{PASS_BLEND_STEPS, PASS_COUNT, blend_pass, pass_store_table};
use super::frame::{DrawnFrame, FrameHead};
#[cfg(test)]
use super::halo::compute_supersample_halo_pad;
use super::paint::fill_background;
use super::surface::{alloc_budgeted_pixmap, straight_image};
use super::{BlurLook, FigmaRounding, RasterOptions};

const SS_BASE_BAND_CAP_BYTES: usize = 6 * 1024 * 1024;
const SS_MIN_BAND_CAP_BYTES: usize = 256 * 1024;
const SS_MIN_BAND_H: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SupersamplePlan {
    /// The size or scale is no positive number.
    Inactive,
    EdgeLimitFallback {
        ss_w: u32,
        max_edge: u32,
    },
    BudgetFallback {
        available_bytes: usize,
        required_bytes: usize,
    },
    Active(Bands),
}

#[cfg(test)]
impl SupersamplePlan {
    pub(super) fn is_multi_band(self) -> bool {
        matches!(self, Self::Active(bands) if bands.multi_band)
    }
}

/// How a canvas is cut into bands of whole output rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Bands {
    /// Texels.
    ss_w: u32,
    scratch_h: u32,
    /// Output rows.
    band_h: u32,
    pad: u32,
    multi_band: bool,
}

#[cfg(test)]
pub(super) fn plan_banded_supersample(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    roots: Option<&[(OccurrenceId, NodeId)]>,
    budget: &RequestMemoryBudget,
    px_w: u32,
    px_h: u32,
    (scale, kernel): (f32, BlurKernel),
) -> SupersamplePlan {
    let pad = compute_supersample_halo_pad(doc, resolved, roots, (scale, kernel));
    plan_bands(offered_bytes(budget), [px_w, px_h], scale, 2, pad)
}

/// What a band may take of the free memory.
fn offered_bytes(budget: &RequestMemoryBudget) -> usize {
    budget.remaining_bytes() / 2
}

fn min_scratch_rows(factor: u32, pad: u32) -> u32 {
    pad.saturating_mul(2)
        .saturating_add(SS_MIN_BAND_H)
        .saturating_mul(factor)
}

/// The size of a band for a canvas that memory does not limit.
fn wanted_band_bytes([px_w, px_h]: [u32; 2], factor: u32, pad: u32) -> usize {
    let row_bytes = (px_w.saturating_mul(factor) as usize).saturating_mul(4);
    let min_band_bytes = row_bytes.saturating_mul(min_scratch_rows(factor, pad) as usize);
    let canvas_bytes = (px_w as usize)
        .saturating_mul(px_h as usize)
        .saturating_mul(4);
    // Twice the minimum band keeps a large halo from redrawing most rows many times over.
    (canvas_bytes / 2)
        .clamp(SS_MIN_BAND_CAP_BYTES, SS_BASE_BAND_CAP_BYTES)
        .max(min_band_bytes.saturating_mul(2))
}

/// Whether [`plan_bands`] looks at the free memory, and finds less than the canvas asks for.
fn is_short_of_memory(available: usize, size: [u32; 2], factor: u32, pad: u32) -> bool {
    size[0].saturating_mul(factor) <= MAX_RENDER_EDGE
        && available < wanted_band_bytes(size, factor, pad)
}

/// Bands of a canvas with `factor` texels along each side of an output pixel, 1 or 2; `pad` is in output pixels.
fn plan_bands(
    available: usize,
    [px_w, px_h]: [u32; 2],
    scale: f32,
    factor: u32,
    pad: u32,
) -> SupersamplePlan {
    if !scale.is_finite() || scale <= 0.0 || px_w == 0 || px_h == 0 {
        return SupersamplePlan::Inactive;
    }
    let ss_w = px_w.saturating_mul(factor);
    if ss_w > MAX_RENDER_EDGE {
        return SupersamplePlan::EdgeLimitFallback {
            ss_w,
            max_edge: MAX_RENDER_EDGE,
        };
    }
    let row_bytes = (ss_w as usize).saturating_mul(4);
    let min_ss_h = min_scratch_rows(factor, pad);
    let cap = wanted_band_bytes([px_w, px_h], factor, pad).min(available);
    let max_ss_h = (cap / row_bytes)
        .min((MAX_CPU_RENDER_PIXELS / u64::from(ss_w)) as usize)
        .min(MAX_RENDER_EDGE as usize) as u32;

    if let Some(full_ss_h) = px_h.checked_mul(factor)
        && full_ss_h <= max_ss_h
    {
        return SupersamplePlan::Active(Bands {
            ss_w,
            scratch_h: full_ss_h,
            band_h: px_h,
            pad: 0,
            multi_band: false,
        });
    }

    if max_ss_h < min_ss_h {
        let needed_ss_h = px_h.saturating_mul(factor).min(min_ss_h);
        let effective_avail = row_bytes.saturating_mul(max_ss_h as usize).min(available);
        return SupersamplePlan::BudgetFallback {
            available_bytes: effective_avail,
            required_bytes: row_bytes.saturating_mul(needed_ss_h as usize),
        };
    }

    let band_h = (max_ss_h / factor)
        .saturating_sub(pad.saturating_mul(2))
        .min(px_h)
        .max(SS_MIN_BAND_H);
    let scratch_h = band_h
        .saturating_add(pad.saturating_mul(2))
        .min(px_h)
        .saturating_mul(factor);
    SupersamplePlan::Active(Bands {
        ss_w,
        scratch_h,
        band_h,
        pad,
        multi_band: band_h < px_h,
    })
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

/// Prepares `backend` for a canvas with `factor` texels along each side of an output pixel, and returns its viewport and scale.
pub(super) fn set_up_replay(
    backend: &mut CpuTinySkiaBackend<'_>,
    list: &DisplayList,
    scale: f32,
    factor: u8,
    rounding: FigmaRounding,
    look: BlurLook,
) -> (Transform, f32) {
    backend.rounding = rounding;
    backend.look = look;
    backend.sampling = ImageSampling::of_export(list.is_bicubic, rounding, factor);
    backend.supersample = u32::from(factor);
    let eff_scale = scale * f32::from(factor);
    // The list may be recorded relative to another origin than the crop of the frame.
    let [x, y, ..] = list.crop_bounds;
    let viewport = Transform::from_scale(eff_scale, eff_scale).pre_translate(-x, -y);
    (viewport, eff_scale)
}

/// One frame, on its way from the display list to the canvas.
struct Scene<'s, 'a> {
    backend: CpuTinySkiaBackend<'a>,
    display_list: &'s DisplayList,
    canvas: &'s mut Pixmap,
    background: Option<ColorRgba>,
    scale: f32,
    rounding: FigmaRounding,
    look: BlurLook,
    budget: &'s RequestMemoryBudget,
    diagnostics: Vec<CapabilityDiagnostic>,
    /// Whether free memory decided anything so far.
    is_budget_bound: bool,
}

impl Scene<'_, '_> {
    fn at_factor(&mut self, factor: u8) -> (Transform, f32) {
        let (list, scale) = (self.display_list, self.scale);
        let (rounding, look) = (self.rounding, self.look);
        set_up_replay(&mut self.backend, list, scale, factor, rounding, look)
    }

    /// Bands for `factor`, by the memory that is free now.
    fn plan(&mut self, factor: u8, pad: u32) -> SupersamplePlan {
        let (size, factor) = (
            [self.canvas.width(), self.canvas.height()],
            u32::from(factor),
        );
        let available = offered_bytes(self.budget);
        self.is_budget_bound |= is_short_of_memory(available, size, factor, pad);
        plan_bands(available, size, self.scale, factor, pad)
    }

    /// Draws the four passes band by band; returns the limit that stopped it, with a canvas that must be drawn anew.
    fn replay_bands(&mut self, bands: Bands, factor: u8) -> DesignResult<Option<String>> {
        let Bands {
            ss_w,
            scratch_h,
            band_h,
            pad,
            multi_band,
        } = bands;
        let (mut band, _band_res) = match alloc_budgeted_pixmap(self.budget, ss_w, scratch_h) {
            Ok(found) => found,
            Err(DesignError::LimitExceeded { .. }) => {
                self.is_budget_bound = true;
                return Ok(Some(format!(
                    "insufficient memory budget for {factor}x supersample band ({ss_w}x{scratch_h})"
                )));
            }
            Err(error) => return Err(error),
        };
        let (whole_ts, eff_scale) = self.at_factor(factor);
        let texels = u32::from(factor);
        let px_h = self.canvas.height();
        let mut y0 = 0;
        while y0 < px_h {
            let y1 = y0.saturating_add(band_h).min(px_h);
            let pad_top = pad.min(y0);
            let shift = -((y0 - pad_top) as f32) * f32::from(factor);
            let mut memo = TextureSourceMemo::new(self.display_list);
            for (pass, weight) in PASSES_IN_ORDER {
                fill_background(&mut band, self.background);
                let params = CpuReplayParams {
                    viewport_ts: Transform::from_translate(0.0, shift).pre_concat(whole_ts),
                    eff_scale,
                    passes: Passes::One(pass),
                    band_cull_active: multi_band,
                    band_cull_pad_px: if multi_band {
                        (pad * texels) as f32
                    } else {
                        0.0
                    },
                };
                let replayed = self.backend.replay_band_into_pixmap_with_memo(
                    self.display_list,
                    &mut band,
                    params,
                    pad_top * texels..(pad_top + y1 - y0) * texels,
                    &mut self.diagnostics,
                    &mut memo,
                );
                match replayed {
                    Ok(()) => {}
                    Err(DesignError::LimitExceeded { limit, actual, max }) => {
                        self.diagnostics.clear();
                        // Of any name, because the replay renames some shortages, as `TEXTURE_SOURCE_MEMO_BYTES`.
                        self.is_budget_bound = true;
                        return Ok(Some(format!(
                            "{factor}x supersample pass exceeded {limit} ({actual} > {max})"
                        )));
                    }
                    Err(error) => return Err(error),
                }
                let rows = [pad_top, y0, y1 - y0];
                if factor == 1 {
                    blend_1x_band_into_canvas(&band, self.canvas, rows, weight);
                } else {
                    let rounding = self.rounding;
                    downsample_2x_band_into_canvas(&band, self.canvas, rows, rounding, weight);
                }
            }
            y0 = y1;
        }
        Ok(None)
    }

    /// Draws the mean of all passes straight onto the canvas, which takes no more memory.
    fn replay_mean(&mut self) -> DesignResult<()> {
        fill_background(self.canvas, self.background);
        let (viewport_ts, eff_scale) = self.at_factor(1);
        let params = CpuReplayParams {
            viewport_ts,
            eff_scale,
            passes: Passes::Mean,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        self.backend.replay_into_pixmap(
            self.display_list,
            self.canvas,
            params,
            &mut self.diagnostics,
        )
    }
}

/// Blends a pass that has one texel for each output pixel onto those before it (S4).
fn blend_1x_band_into_canvas(
    band: &Pixmap,
    canvas: &mut Pixmap,
    [src_y0, dst_y0, rows]: [u32; 3],
    weight: u8,
) {
    let width = canvas.width() as usize * 4;
    let bytes = |first: u32| first as usize * width..(first + rows) as usize * width;
    let below = canvas.data_mut()[bytes(dst_y0)].iter_mut();
    for (below, pass) in below.zip(&band.data()[bytes(src_y0)]) {
        *below = blend_pass(*pass, *below, weight);
    }
}

/// Draws the frame of [`super::frame::render_frame`] with this backend; `backend_diag` says why it is not the one asked for.
pub(super) fn draw_on_cpu(
    head: FrameHead,
    opts: &RasterOptions,
    assets: &dyn AssetLookup,
    backend_diag: Option<CapabilityDiagnostic>,
    record: impl FnOnce() -> DesignResult<DisplayList>,
    halo_pad: &dyn Fn() -> u32,
) -> DesignResult<DrawnFrame> {
    let (px_w, px_h, scale) = head.surface_size(opts)?;
    let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;
    let mut list = record()?;
    let _span = crate::perf::span(crate::perf::Stage::CpuReplay);

    let mut scene = Scene {
        backend: CpuTinySkiaBackend::new(assets, opts.budget.clone()),
        display_list: &list,
        canvas: &mut canvas,
        background: head.background,
        scale,
        rounding: opts.rounding,
        look: opts.look,
        budget: &opts.budget,
        diagnostics: Vec::new(),
        is_budget_bound: false,
    };
    let plan = scene.plan(2, halo_pad());
    let mut fallback_diags = Vec::new();
    let is_doubled = match plan {
        SupersamplePlan::Active(bands) => match scene.replay_bands(bands, 2)? {
            None => true,
            Some(reason) => {
                // A fresh backend releases the failed pass's decoded images and stroke cache.
                scene.backend = CpuTinySkiaBackend::new(assets, opts.budget.clone());
                fallback_diags.push(supersample_fallback_diag(
                    "SupersampleBudgetFallback",
                    format!("{reason}; falling back to 1x rendering"),
                ));
                false
            }
        },
        SupersamplePlan::EdgeLimitFallback { ss_w, max_edge } => {
            fallback_diags.push(supersample_fallback_diag(
                "SupersampleEdgeLimitFallback",
                format!(
                    "2x supersample width ({ss_w}px) exceeds MAX_RENDER_EDGE ({max_edge}px); falling back to 1x rendering"
                ),
            ));
            false
        }
        SupersamplePlan::BudgetFallback {
            available_bytes,
            required_bytes,
        } => {
            fallback_diags.push(supersample_fallback_diag(
                "SupersampleBudgetFallback",
                format!(
                    "available supersample budget ({available_bytes} bytes) below minimum 2x band requirement ({required_bytes} bytes); falling back to 1x rendering"
                ),
            ));
            false
        }
        SupersamplePlan::Inactive => false,
    };
    if !is_doubled {
        let plan = scene.plan(1, halo_pad());
        let failed = match plan {
            SupersamplePlan::Active(bands) => scene.replay_bands(bands, 1)?,
            _ => Some("too little memory for a band of its own".to_owned()),
        };
        if let Some(reason) = failed {
            scene.backend = CpuTinySkiaBackend::new(assets, opts.budget.clone());
            scene.replay_mean()?;
            fallback_diags.push(supersample_fallback_diag(
                "CpuPassesMerged",
                format!(
                    "a pass at 1x: {reason}; the four samples of a texel are averaged before they are blended"
                ),
            ));
        }
    }
    let Scene {
        backend,
        diagnostics: replay_diagnostics,
        is_budget_bound,
        ..
    } = scene;
    let has_picture = |cmd: &PaintCmd| matches!(cmd, PaintCmd::DrawSvgIcon { .. });
    let approximation = (list.commands.iter())
        .any(has_picture)
        .then(cpu_approximation_diag);

    let mut diagnostics = std::mem::take(&mut list.diagnostics);
    // Release IR and decoded-image reservations before PNG encoding charges the same budget.
    drop(backend);
    drop(list);

    let replayed = fallback_diags.into_iter().chain(replay_diagnostics);
    let about_backend = backend_diag.into_iter().chain(approximation);
    extend_diagnostics_dedup(&mut diagnostics, replayed.chain(about_backend));

    Ok(DrawnFrame {
        image: straight_image(canvas, canvas_res, opts.rounding),
        scale,
        diagnostics,
        backend_used: ResolvedRenderBackend::Cpu,
        is_budget_bound,
    })
}

#[cfg(test)]
#[path = "supersample_tests.rs"]
mod tests;
