use std::io::Write as _;

use sha2::{Digest, Sha256};
use tiny_skia::{Mask, Pixmap, PremultipliedColorU8};

use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, ResolvedRenderBackend, RgbaImage};
use crate::limits::{
    MAX_IMAGE_DECODED_BYTES, MAX_RENDER_EDGE, MAX_RENDER_PIXELS, MemoryReservation,
    RequestMemoryBudget,
};

use super::exact::unpremultiply_pixels;
use super::{FigmaRounding, RasterOptions, RasterOutput};

pub const MAX_SURFACE_BYTES: usize = (MAX_RENDER_PIXELS as usize) * 4;
pub const MAX_DECODED_IMAGE_BUFFER_BYTES: usize = MAX_IMAGE_DECODED_BYTES;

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

/// Figma rounds export edges up; the `1e-2` slack absorbs `f32` noise such as `1100.00195`.
pub(crate) fn ceil_surface_edge(size: f32) -> u32 {
    (f64::from(size) - 1e-2).ceil().max(1.0) as u32
}

impl RasterOptions {
    pub(crate) fn surface_size(&self, base_w: f32, base_h: f32) -> DesignResult<(u32, u32, f32)> {
        compute_surface_size(base_w, base_h, self)
    }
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
    let px_w = ceil_surface_edge(base_w * scale);
    let px_h = ceil_surface_edge(base_h * scale);
    Ok((px_w, px_h, scale))
}

pub(super) fn finalize_raster_output(
    canvas: Pixmap,
    canvas_res: MemoryReservation,
    rounding: FigmaRounding,
    scale_applied: f32,
    diagnostics: Vec<CapabilityDiagnostic>,
    backend_used: ResolvedRenderBackend,
    budget: &RequestMemoryBudget,
) -> DesignResult<RasterOutput> {
    let width = canvas.width();
    let height = canvas.height();
    let mut pixels = canvas.take();
    unpremultiply_pixels(&mut pixels, rounding);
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
        backend_used,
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
