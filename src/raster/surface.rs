use std::collections::BTreeSet;
use std::io::Write as _;

use sha2::{Digest, Sha256};
use tiny_skia::{
    BlendMode as SkiaBlendMode, FilterQuality, IntRect, Mask, Pixmap, PixmapPaint, Point,
    PremultipliedColorU8, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{AkDesignDocument, CapabilityDiagnostic, EffectKind, NodeRecord, RgbaImage};
use crate::layout::ResolvedOccurrence;
use crate::limits::{
    MAX_IMAGE_DECODED_BYTES, MAX_RENDER_EDGE, MAX_RENDER_PIXELS, MemoryReservation,
    RequestMemoryBudget,
};

use super::effects::clamp_effect_sigma;
use super::geometry::build_node_path;
use super::transforms::{
    compute_crop_bounds_from_world_ts, skia_to_transform2d, subtree_has_unbounded_ink,
};
use super::{RasterOptions, RasterOutput, RenderSession};

pub const MAX_SURFACE_BYTES: usize = (MAX_RENDER_PIXELS as usize) * 4;
pub const MAX_DECODED_IMAGE_BUFFER_BYTES: usize = MAX_IMAGE_DECODED_BYTES;
const SS_BAND_CAP_BYTES: usize = 6 * 1024 * 1024;
pub(super) const SS_MAX_PAD_PX: u32 = 64;
const SS_MIN_BAND_H: u32 = 16;

pub(super) enum SupersamplePlan {
    Inactive,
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
    budget: &RequestMemoryBudget,
    px_w: u32,
    px_h: u32,
    scale: f32,
) -> SupersamplePlan {
    if scale > 2.0 || px_w == 0 || px_h == 0 || px_w.saturating_mul(2) > MAX_RENDER_EDGE {
        return SupersamplePlan::Inactive;
    }
    let pad = super::compute_supersample_halo_pad(doc, scale);
    let ss_w = px_w.saturating_mul(2);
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
        return SupersamplePlan::BudgetFallback {
            available_bytes: available,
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

pub(crate) fn alloc_budgeted_pixmap(
    budget: &RequestMemoryBudget,
    width: u32,
    height: u32,
) -> DesignResult<(Pixmap, MemoryReservation)> {
    if width == 0 || height == 0 {
        return Err(DesignError::InvalidParams(
            "render surface dimensions must be non-zero".to_owned(),
        ));
    }
    if width > MAX_RENDER_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(width),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    if height > MAX_RENDER_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(height),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_RENDER_PIXELS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_PIXELS",
            actual: pixels,
            max: MAX_RENDER_PIXELS,
        });
    }
    let bytes = usize::try_from(pixels.saturating_mul(4)).unwrap_or(usize::MAX);
    if bytes > MAX_SURFACE_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SURFACE_BYTES",
            actual: bytes as u64,
            max: MAX_SURFACE_BYTES as u64,
        });
    }
    let reservation = budget.try_reserve(bytes)?;
    let pixmap = Pixmap::new(width, height).ok_or_else(|| {
        DesignError::Render(format!("failed to allocate {width}x{height} pixmap"))
    })?;
    Ok((pixmap, reservation))
}

pub(crate) fn alloc_budgeted_mask(
    budget: &RequestMemoryBudget,
    width: u32,
    height: u32,
) -> DesignResult<(Mask, MemoryReservation)> {
    if width == 0 || height == 0 {
        return Err(DesignError::InvalidParams(
            "mask dimensions must be non-zero".to_owned(),
        ));
    }
    if width > MAX_RENDER_EDGE || height > MAX_RENDER_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(width.max(height)),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_RENDER_PIXELS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_PIXELS",
            actual: pixels,
            max: MAX_RENDER_PIXELS,
        });
    }
    let bytes = usize::try_from(pixels).unwrap_or(usize::MAX);
    let reservation = budget.try_reserve(bytes)?;
    let mask = Mask::new(width, height)
        .ok_or_else(|| DesignError::Render(format!("failed to allocate {width}x{height} mask")))?;
    Ok((mask, reservation))
}

struct BudgetedVecWriter<'a> {
    budget: &'a RequestMemoryBudget,
    buf: Vec<u8>,
    res: MemoryReservation,
    error: Option<DesignError>,
}

impl<'a> BudgetedVecWriter<'a> {
    fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        let res = budget.try_reserve(0)?;
        Ok(Self {
            budget,
            buf: Vec::new(),
            res,
            error: None,
        })
    }

    fn take_error(&mut self) -> Option<DesignError> {
        self.error.take()
    }
}

impl std::io::Write for BudgetedVecWriter<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.error.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "request memory budget exceeded",
            ));
        }
        if data.is_empty() {
            return Ok(0);
        }
        let Some(needed) = self.buf.len().checked_add(data.len()) else {
            self.error = Some(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            });
            return Err(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "PNG output length overflow",
            ));
        };
        let old_cap = self.buf.capacity();
        if needed > old_cap {
            let _copy_overlap = if old_cap > 0 {
                match self.budget.try_reserve(old_cap) {
                    Ok(r) => Some(r),
                    Err(err) => {
                        self.error = Some(err);
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::OutOfMemory,
                            "request memory budget exceeded",
                        ));
                    }
                }
            } else {
                None
            };
            let grown = needed.max(old_cap.saturating_mul(2)).max(4096);
            let target_cap = if self.res.resize(grown).is_ok() {
                grown
            } else {
                match self.res.resize(needed) {
                    Ok(()) => needed,
                    Err(err) => {
                        self.error = Some(err);
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::OutOfMemory,
                            "request memory budget exceeded",
                        ));
                    }
                }
            };
            self.buf.reserve_exact(target_cap - self.buf.len());
            if self.buf.capacity() != self.res.bytes()
                && let Err(err) = self.res.resize(self.buf.capacity())
            {
                self.error = Some(err);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "request memory budget exceeded",
                ));
            }
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn encode_rgba_png_deterministic(rgba: &RgbaImage) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    let (bytes, _res) = encode_rgba_png_deterministic_budgeted(rgba, &budget)?;
    Ok(bytes)
}

pub fn encode_rgba_png_deterministic_budgeted(
    rgba: &RgbaImage,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    const STREAM_CHUNK: usize = 32 * 1024;
    const FLATE2_WRITER_BUF_BYTES: usize = 32 * 1024;
    const PNG_COMPRESSOR_SCRATCH_BYTES: usize = 512 * 1024;
    if rgba.width == 0 || rgba.height == 0 {
        return Err(DesignError::InvalidParams(
            "cannot encode empty RGBA image".to_owned(),
        ));
    }
    let expected = (rgba.width as usize)
        .checked_mul(rgba.height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| DesignError::InvalidParams("RGBA image size overflow".to_owned()))?;
    if rgba.pixels.len() != expected {
        return Err(DesignError::InvalidParams(format!(
            "RGBA pixel buffer length {} != expected {expected}",
            rgba.pixels.len()
        )));
    }
    let row_bytes = (rgba.width as usize).saturating_mul(4);
    let scratch_bytes = row_bytes
        .saturating_mul(3)
        .saturating_add(STREAM_CHUNK)
        .saturating_add(FLATE2_WRITER_BUF_BYTES)
        .saturating_add(PNG_COMPRESSOR_SCRATCH_BYTES);
    let scratch_res = budget.try_reserve(scratch_bytes)?;
    let mut sink = BudgetedVecWriter::new(budget)?;
    let encode_res: Result<(), png::EncodingError> = (|| {
        let mut encoder = png::Encoder::new(&mut sink, rgba.width, rgba.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Balanced);
        encoder.set_filter(png::Filter::Paeth);
        let mut writer = encoder.write_header()?;
        {
            let mut stream = writer.stream_writer_with_size(STREAM_CHUNK)?;
            stream.write_all(&rgba.pixels)?;
            stream.finish()?;
        }
        writer.finish()?;
        Ok(())
    })();
    if let Some(err) = sink.take_error() {
        return Err(err);
    }
    if let Err(err) = encode_res {
        return Err(DesignError::Render(format!("png encoding failed: {err}")));
    }
    drop(scratch_res);
    Ok((sink.buf, sink.res))
}

pub(super) fn compute_surface_size(
    base_w: f32,
    base_h: f32,
    opts: &RasterOptions,
) -> DesignResult<(u32, u32, f32)> {
    if !opts.scale.is_finite() || opts.scale <= 0.0 {
        return Err(DesignError::InvalidParams(format!(
            "invalid raster scale {}: expected finite positive number",
            opts.scale
        )));
    }
    let mut scale = opts.scale;
    if let Some(max_edge) = opts.max_edge
        && max_edge > 0
    {
        let raw_max = (base_w * scale).max(base_h * scale);
        if raw_max > max_edge as f32 {
            scale *= (max_edge as f32) / raw_max;
        }
    }
    let px_w = (base_w * scale).round().max(1.0) as u32;
    let px_h = (base_h * scale).round().max(1.0) as u32;
    Ok((px_w, px_h, scale))
}

pub(super) fn finalize_raster_output(
    canvas: Pixmap,
    canvas_res: MemoryReservation,
    scale_applied: f32,
    diagnostics: Vec<CapabilityDiagnostic>,
    budget: &RequestMemoryBudget,
) -> DesignResult<RasterOutput> {
    let width = canvas.width();
    let height = canvas.height();
    let pixels = canvas.take_demultiplied();
    let image = RgbaImage {
        width,
        height,
        pixels,
        budget_guard: crate::limits::ReservationHandle::from_reservation(canvas_res),
    };
    let (png_bytes, png_res) = encode_rgba_png_deterministic_budgeted(&image, budget)?;
    let png_sha256 = hex::encode(Sha256::digest(&png_bytes));
    Ok(RasterOutput {
        image,
        png_bytes,
        png_sha256,
        scale_applied,
        diagnostics,
        budget_guard: crate::limits::ReservationHandle::from_reservation(png_res),
    })
}

pub(super) fn source_over_premul(
    fg: PremultipliedColorU8,
    bg: PremultipliedColorU8,
) -> PremultipliedColorU8 {
    let fa = fg.alpha();
    if fa == 255 {
        return fg;
    }
    if fa == 0 {
        return bg;
    }
    let inv_a = 1.0 - f32::from(fa) / 255.0;
    let na = (f32::from(fa) + f32::from(bg.alpha()) * inv_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    let nr = (f32::from(fg.red()) + f32::from(bg.red()) * inv_a)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let ng = (f32::from(fg.green()) + f32::from(bg.green()) * inv_a)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let nb = (f32::from(fg.blue()) + f32::from(bg.blue()) * inv_a)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    PremultipliedColorU8::from_rgba(nr, ng, nb, na).unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

pub(super) fn lerp_premul_pixel(
    dst: PremultipliedColorU8,
    src: PremultipliedColorU8,
    alpha: f32,
) -> PremultipliedColorU8 {
    if (alpha - 1.0).abs() <= 1e-5 {
        return src;
    }
    let inv = 1.0 - alpha;
    let na = (f32::from(dst.alpha()) * inv + f32::from(src.alpha()) * alpha)
        .round()
        .clamp(0.0, 255.0) as u8;
    let nr = (f32::from(dst.red()) * inv + f32::from(src.red()) * alpha)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let ng = (f32::from(dst.green()) * inv + f32::from(src.green()) * alpha)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let nb = (f32::from(dst.blue()) * inv + f32::from(src.blue()) * alpha)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    PremultipliedColorU8::from_rgba(nr, ng, nb, na).unwrap_or(PremultipliedColorU8::TRANSPARENT)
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
        let pad_px = 64.0 * self.scale;
        if !pad_px.is_finite() {
            return false;
        }
        (max_y + pad_px) < 0.0 || (min_y - pad_px) > target_height as f32
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn compute_pass_through_roi(
        &self,
        occ: &ResolvedOccurrence<'_>,
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        cw: u32,
        ch: u32,
        layer_blur_radius: Option<f32>,
    ) -> Option<(i32, i32, u32, u32)> {
        if cw == 0 || ch == 0 {
            return None;
        }
        let Some(inv_vp) = self.viewport_ts.invert() else {
            return Some((0, 0, cw, ch));
        };
        let mut check_visited = BTreeSet::new();
        if subtree_has_unbounded_ink(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ,
            &mut check_visited,
        ) {
            return Some((0, 0, cw, ch));
        }
        let node_world_ts_2d = skia_to_transform2d(inv_vp.pre_concat(world_ts));
        let (bx, by, bw, bh) = compute_crop_bounds_from_world_ts(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ,
            node_world_ts_2d,
            abs_origin,
            w,
            h,
        );
        if !bx.is_finite() || !by.is_finite() || !bw.is_finite() || !bh.is_finite() {
            return Some((0, 0, cw, ch));
        }
        let corners = [
            Point::from_xy(bx, by),
            Point::from_xy(bx + bw, by),
            Point::from_xy(bx + bw, by + bh),
            Point::from_xy(bx, by + bh),
        ];
        let mut c_min_x = f32::INFINITY;
        let mut c_min_y = f32::INFINITY;
        let mut c_max_x = f32::NEG_INFINITY;
        let mut c_max_y = f32::NEG_INFINITY;
        for mut pt in corners {
            self.viewport_ts.map_point(&mut pt);
            if !pt.x.is_finite() || !pt.y.is_finite() {
                return Some((0, 0, cw, ch));
            }
            c_min_x = c_min_x.min(pt.x);
            c_min_y = c_min_y.min(pt.y);
            c_max_x = c_max_x.max(pt.x);
            c_max_y = c_max_y.max(pt.y);
        }
        let layer_pad = layer_blur_radius.map_or(0_i64, |r| {
            (f64::from(clamp_effect_sigma(r, self.scale)) * 3.0)
                .ceil()
                .clamp(0.0, 256.0) as i64
        });
        let bg_pad = occ
            .node
            .effects
            .iter()
            .filter(|e| e.visible)
            .filter_map(|e| match e.kind {
                EffectKind::BackgroundBlur { radius } => Some(
                    (f64::from(clamp_effect_sigma(radius, self.scale)) * 3.0)
                        .ceil()
                        .clamp(0.0, 256.0) as i64,
                ),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let extra_pad = layer_pad.max(bg_pad) + 4;
        let min_x = (f64::from(c_min_x).floor().clamp(-1e9, 1e9) as i64 - extra_pad).max(0);
        let min_y = (f64::from(c_min_y).floor().clamp(-1e9, 1e9) as i64 - extra_pad).max(0);
        let max_x =
            (f64::from(c_max_x).ceil().clamp(-1e9, 1e9) as i64 + extra_pad).min(i64::from(cw));
        let max_y =
            (f64::from(c_max_y).ceil().clamp(-1e9, 1e9) as i64 + extra_pad).min(i64::from(ch));
        if min_x >= max_x || min_y >= max_y {
            return None;
        }
        Some((
            min_x as i32,
            min_y as i32,
            (max_x - min_x) as u32,
            (max_y - min_y) as u32,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn blur_and_blend_pass_through_roi(
        &mut self,
        target: &mut Pixmap,
        blended: &Pixmap,
        roi_x: i32,
        roi_y: i32,
        sigma: f32,
        alpha: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let rw = blended.width() as usize;
        let rh = blended.height() as usize;
        if rw == 0 || rh == 0 {
            return Ok(());
        }
        let radius = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as usize;
        let size = radius * 2 + 1;
        let mut kernel = Vec::with_capacity(size);
        let denom = 2.0 * sigma * sigma;
        let mut sum = 0.0_f32;
        for i in 0..size {
            let d = i as f32 - radius as f32;
            let weight = (-(d * d) / denom).exp();
            kernel.push(weight);
            sum += weight;
        }
        if sum > 0.0 {
            for weight in &mut kernel {
                *weight /= sum;
            }
        }

        let ring_len = size.min(rh);
        let ring_elems = ring_len.checked_mul(rw).ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        })?;
        let ring_bytes = ring_elems
            .checked_mul(std::mem::size_of::<[i16; 4]>())
            .and_then(|b| b.checked_add(rw.saturating_mul(std::mem::size_of::<[f32; 4]>())))
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        let _ring_res = self.try_reserve_evicting(ring_bytes)?;

        const Q_SCALE: f32 = 64.0;
        const INV_Q_SCALE: f32 = 1.0 / 64.0;
        let mut ring: Vec<[i16; 4]> = vec![[0_i16; 4]; ring_elems];
        let mut row_delta: Vec<[f32; 4]> = vec![[0.0_f32; 4]; rw];
        let cw_usize = cw as usize;
        let rx_usize = roi_x as usize;
        let ry_usize = roi_y as usize;
        let r_isize = radius as isize;
        let rw_isize = rw as isize;
        let rh_isize = rh as isize;
        let blended_pixels = blended.pixels();
        let clip_data = clip_mask.and_then(|m| {
            if m.width() == cw && m.height() == ch {
                Some(m.data())
            } else {
                None
            }
        });

        let fill_horiz_row = |src_y: usize,
                              target_pixels: &[PremultipliedColorU8],
                              row_delta: &mut [[f32; 4]],
                              ring: &mut [[i16; 4]]| {
            let t_row = (ry_usize + src_y) * cw_usize + rx_usize;
            let b_row = src_y * rw;
            for (x, slot) in row_delta.iter_mut().enumerate() {
                let bp = blended_pixels[b_row + x];
                let tp = target_pixels[t_row + x];
                *slot = [
                    f32::from(bp.red()) - f32::from(tp.red()),
                    f32::from(bp.green()) - f32::from(tp.green()),
                    f32::from(bp.blue()) - f32::from(tp.blue()),
                    f32::from(bp.alpha()) - f32::from(tp.alpha()),
                ];
            }
            let ring_row = (src_y % ring_len) * rw;
            for x in 0..rw {
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sx = (x as isize + ki as isize - r_isize).clamp(0, rw_isize - 1) as usize;
                    let px = row_delta[sx];
                    acc[0] += px[0] * weight;
                    acc[1] += px[1] * weight;
                    acc[2] += px[2] * weight;
                    acc[3] += px[3] * weight;
                }
                ring[ring_row + x] = [
                    (acc[0] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                    (acc[1] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                    (acc[2] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                    (acc[3] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                ];
            }
        };

        let target_pixels = target.pixels_mut();
        let prefill_end = radius.min(rh - 1);
        for sy in 0..=prefill_end {
            fill_horiz_row(sy, target_pixels, &mut row_delta, &mut ring);
        }

        for y in 0..rh {
            if y > 0 && y + radius < rh {
                fill_horiz_row(y + radius, target_pixels, &mut row_delta, &mut ring);
            }
            let dst_row = (ry_usize + y) * cw_usize;
            for x in 0..rw {
                let dst_idx = dst_row + rx_usize + x;
                let eff_alpha = match clip_data {
                    Some(cd) => {
                        let cov = cd[dst_idx];
                        if cov == 0 {
                            continue;
                        }
                        alpha * (f32::from(cov) / 255.0)
                    }
                    None => alpha,
                };
                if eff_alpha <= 0.0 {
                    continue;
                }
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sy = (y as isize + ki as isize - r_isize).clamp(0, rh_isize - 1) as usize;
                    let q = ring[(sy % ring_len) * rw + x];
                    acc[0] += f32::from(q[0]) * weight;
                    acc[1] += f32::from(q[1]) * weight;
                    acc[2] += f32::from(q[2]) * weight;
                    acc[3] += f32::from(q[3]) * weight;
                }
                let d0 = acc[0] * INV_Q_SCALE;
                let d1 = acc[1] * INV_Q_SCALE;
                let d2 = acc[2] * INV_Q_SCALE;
                let d3 = acc[3] * INV_Q_SCALE;
                let dst = &mut target_pixels[dst_idx];
                let na = (f32::from(dst.alpha()) + eff_alpha * d3)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let max_c = f32::from(na);
                let nr = (f32::from(dst.red()) + eff_alpha * d0)
                    .round()
                    .clamp(0.0, max_c) as u8;
                let ng = (f32::from(dst.green()) + eff_alpha * d1)
                    .round()
                    .clamp(0.0, max_c) as u8;
                let nb = (f32::from(dst.blue()) + eff_alpha * d2)
                    .round()
                    .clamp(0.0, max_c) as u8;
                *dst = PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                    .unwrap_or(PremultipliedColorU8::TRANSPARENT);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn composite_isolated_normal_with_bg_blur(
        &mut self,
        target: &mut Pixmap,
        layer: &Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        opacity: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let bg_region = if let Some(path) = build_node_path(node, w, h)?
            && let Some(transformed) = path.transform(world_ts)
        {
            let max_pad = node
                .effects
                .iter()
                .filter(|e| e.visible)
                .filter_map(|e| match e.kind {
                    EffectKind::BackgroundBlur { radius } => {
                        let sigma = clamp_effect_sigma(radius, self.scale);
                        (sigma > 0.05)
                            .then_some((f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64 + 1)
                    }
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            if max_pad > 0 {
                let b = transformed.bounds();
                let min_x = (f64::from(b.left()).floor().clamp(-1e9, 1e9) as i64 - max_pad).max(0);
                let min_y = (f64::from(b.top()).floor().clamp(-1e9, 1e9) as i64 - max_pad).max(0);
                let max_x = (f64::from(b.right()).ceil().clamp(-1e9, 1e9) as i64 + max_pad)
                    .min(i64::from(cw));
                let max_y = (f64::from(b.bottom()).ceil().clamp(-1e9, 1e9) as i64 + max_pad)
                    .min(i64::from(ch));
                if min_x < max_x && min_y < max_y {
                    let rw = (max_x - min_x) as u32;
                    let rh = (max_y - min_y) as u32;
                    if let Some(rect) = IntRect::from_xywh(min_x as i32, min_y as i32, rw, rh) {
                        let bg_bytes = (rw as usize)
                            .checked_mul(rh as usize)
                            .and_then(|p| p.checked_mul(4))
                            .unwrap_or(usize::MAX);
                        let bg_res = self.try_reserve_evicting(bg_bytes)?;
                        if let Some(mut bg_sub) = target.clone_rect(rect) {
                            let local_world_ts =
                                world_ts.post_translate(-(min_x as f32), -(min_y as f32));
                            self.apply_background_blurs(
                                &mut bg_sub,
                                node,
                                w,
                                h,
                                local_world_ts,
                                None,
                                1.0,
                            )?;
                            Some((
                                min_x as usize,
                                min_y as usize,
                                rw as usize,
                                rh as usize,
                                bg_sub,
                                bg_res,
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let Some((bx, by, brw, brh, bg_sub, _bg_res)) = bg_region else {
            let pp = PixmapPaint {
                opacity,
                blend_mode: SkiaBlendMode::SourceOver,
                quality: FilterQuality::Nearest,
            };
            target.draw_pixmap(0, 0, layer.as_ref(), &pp, Transform::identity(), clip_mask);
            return Ok(());
        };

        let cw_usize = cw as usize;
        let ch_usize = ch as usize;
        let bx_end = bx + brw;
        let by_end = by + brh;
        let clip_data = clip_mask.and_then(|m| {
            if m.width() == cw && m.height() == ch {
                Some(m.data())
            } else {
                None
            }
        });
        let bg_pixels = bg_sub.pixels();
        let fg_pixels = layer.pixels();
        let dst_pixels = target.pixels_mut();

        for y in 0..ch_usize {
            let row = y * cw_usize;
            let in_bg_y = y >= by && y < by_end;
            let bg_row = if in_bg_y { (y - by) * brw } else { 0 };
            for x in 0..cw_usize {
                let idx = row + x;
                let fg_px = fg_pixels[idx];
                let in_bg = in_bg_y && x >= bx && x < bx_end;
                let dst_px = dst_pixels[idx];
                let bg_px = if in_bg {
                    bg_pixels[bg_row + (x - bx)]
                } else {
                    dst_px
                };
                if fg_px.alpha() == 0 && bg_px == dst_px {
                    continue;
                }
                let eff_alpha = match clip_data {
                    Some(cd) => {
                        let cov = cd[idx];
                        if cov == 0 {
                            continue;
                        }
                        opacity * (f32::from(cov) / 255.0)
                    }
                    None => opacity,
                };
                if eff_alpha <= 0.0 {
                    continue;
                }
                let full_out = source_over_premul(fg_px, bg_px);
                dst_pixels[idx] = lerp_premul_pixel(dst_px, full_out, eff_alpha);
            }
        }
        Ok(())
    }
}
