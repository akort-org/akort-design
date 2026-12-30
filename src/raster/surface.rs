use std::cell::Cell;
use std::io::Write as _;

use tiny_skia::{Mask, Pixmap, PremultipliedColorU8};

use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, RgbaImage};
use crate::limits::{
    MAX_CPU_RENDER_PIXELS, MAX_IMAGE_DECODED_BYTES, MAX_RENDER_EDGE, MAX_RENDER_PIXELS,
    MemoryReservation, RequestMemoryBudget, ReservationHandle,
};

use super::exact::unpremultiply_pixels;
use super::{FigmaRounding, RasterOptions, push_diagnostic_dedup_into};

/// Bytes of the largest surface of the CPU.
pub const MAX_SURFACE_BYTES: usize = (MAX_CPU_RENDER_PIXELS as usize) * 4;
pub const MAX_DECODED_IMAGE_BUFFER_BYTES: usize = MAX_IMAGE_DECODED_BYTES;

/// Most pixels of one picture, by the backend that draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PixelLimit {
    pub(crate) name: &'static str,
    pub(crate) max: u64,
}

impl PixelLimit {
    pub(crate) const CPU: Self = Self {
        name: "MAX_CPU_RENDER_PIXELS",
        max: MAX_CPU_RENDER_PIXELS,
    };
    pub(crate) const GPU: Self = Self {
        name: "MAX_RENDER_PIXELS",
        max: MAX_RENDER_PIXELS,
    };

    /// The number of pixels, if both the sides and that are within the limits.
    pub(crate) fn check(self, size: [u32; 2]) -> DesignResult<usize> {
        let exceeded = |limit, actual, max| Err(DesignError::LimitExceeded { limit, actual, max });
        let [width, height] = size.map(u64::from);
        let longest = width.max(height);
        if longest > u64::from(MAX_RENDER_EDGE) {
            return exceeded("MAX_RENDER_EDGE", longest, u64::from(MAX_RENDER_EDGE));
        }
        let pixels = width * height;
        match usize::try_from(pixels) {
            Ok(fitting) if pixels <= self.max => Ok(fitting),
            _ => exceeded(self.name, pixels, self.max),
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
    let pixels = PixelLimit::CPU.check([width, height])?;
    let reservation = budget.try_reserve(pixels.saturating_mul(4))?;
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
    let pixels = PixelLimit::CPU.check([width, height])?;
    let reservation = budget.try_reserve(pixels)?;
    let mask = Mask::new(width, height)
        .ok_or_else(|| DesignError::Render(format!("failed to allocate {width}x{height} mask")))?;
    Ok((mask, reservation))
}

/// Why a [`BudgetedVecWriter`] stopped keeping bytes.
#[derive(Debug)]
enum Refusal {
    Budget(DesignError),
    TooLong,
}

/// Takes every write, because fdeflate panics when its writer fails; a refusal is kept and raises `stopped`.
struct BudgetedVecWriter<'a> {
    budget: &'a RequestMemoryBudget,
    buf: Vec<u8>,
    res: MemoryReservation,
    max_len: usize,
    refusal: Option<Refusal>,
    stopped: &'a Cell<bool>,
}

impl<'a> BudgetedVecWriter<'a> {
    fn new(
        budget: &'a RequestMemoryBudget,
        max_len: usize,
        stopped: &'a Cell<bool>,
    ) -> DesignResult<Self> {
        Ok(Self {
            budget,
            buf: Vec::new(),
            res: budget.try_reserve(0)?,
            max_len,
            refusal: None,
            stopped,
        })
    }

    fn append(&mut self, data: &[u8]) -> Result<(), Refusal> {
        let needed = self.buf.len().checked_add(data.len());
        let Some(needed) = needed.filter(|needed| *needed <= self.max_len) else {
            return Err(Refusal::TooLong);
        };
        let old_cap = self.buf.capacity();
        if needed > old_cap {
            // Growing may hold the old and the new block at once.
            let _copy_overlap = self.budget.try_reserve(old_cap).map_err(Refusal::Budget)?;
            let doubled = old_cap.saturating_mul(2).max(4096).min(self.max_len);
            let grown = needed.max(doubled);
            let target_cap = if self.res.resize(grown).is_ok() {
                grown
            } else {
                self.res.resize(needed).map_err(Refusal::Budget)?;
                needed
            };
            self.buf.reserve_exact(target_cap - self.buf.len());
            if self.buf.capacity() != self.res.bytes() {
                self.res
                    .resize(self.buf.capacity())
                    .map_err(Refusal::Budget)?;
            }
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }
}

impl std::io::Write for BudgetedVecWriter<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if !self.stopped.get()
            && let Err(refusal) = self.append(data)
        {
            self.refusal = Some(refusal);
            self.stopped.set(true);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What a PNG file has beside its pixels at most, so that no small picture counts as one that got longer.
const PNG_OVERHEAD_BYTES: usize = 1024;

/// How a picture is packed into a PNG file; its pixels are the same either way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PngCompression {
    /// Many times faster, with larger files; a picture that it would make longer than its pixels gets [`Self::Compact`].
    #[default]
    Fast,
    /// DEFLATE at its default level, for small files.
    Compact,
}

impl std::str::FromStr for PngCompression {
    type Err = DesignError;

    fn from_str(value: &str) -> DesignResult<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fast" => Ok(Self::Fast),
            "compact" => Ok(Self::Compact),
            _ => Err(DesignError::InvalidParams(format!(
                "invalid PNG compression `{value}`: expected `fast` or `compact`"
            ))),
        }
    }
}

impl PngCompression {
    const STREAM_CHUNK: usize = 32 * 1024;
    /// Window, hash chains and output buffer of flate2 on miniz_oxide, 352,094 bytes when measured.
    const COMPACT_STATE_BYTES: usize = 384 * 1024;

    fn compression(self) -> png::Compression {
        match self {
            Self::Fast => png::Compression::Fastest,
            Self::Compact => png::Compression::Balanced,
        }
    }

    /// Heap of the encoder besides its output: three rows, one chunk and the state of the compressor.
    fn scratch_bytes(self, row_bytes: usize) -> usize {
        let state = match self {
            Self::Fast => 0,
            Self::Compact => Self::COMPACT_STATE_BYTES,
        };
        row_bytes
            .saturating_mul(3)
            .saturating_add(Self::STREAM_CHUNK + state)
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
    encode_rgba_png_reported(rgba, budget, PngCompression::Fast, &mut Vec::new())
}

/// [`encode_rgba_png_deterministic_budgeted`] with a chosen [`PngCompression`], which adds to `diagnostics` when it had to use another one.
pub fn encode_rgba_png_reported(
    rgba: &RgbaImage,
    budget: &RequestMemoryBudget,
    compression: PngCompression,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let _span = crate::perf::span(crate::perf::Stage::PngEncode);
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
    if compression == PngCompression::Fast {
        let max_len = expected.saturating_add(PNG_OVERHEAD_BYTES);
        let reason = match encode_with(PngCompression::Fast, rgba, budget, max_len) {
            Ok(Some(encoded)) => return Ok(encoded),
            Ok(None) => format!("needs more than the {expected} bytes of the pixels"),
            // Its longer file may be all that does not fit.
            Err(error @ DesignError::LimitExceeded { .. }) => {
                format!("ran out of memory ({error})")
            }
            Err(error) => return Err(error),
        };
        let diagnostic = CapabilityDiagnostic {
            code: "PngCompressionFallback".to_owned(),
            node_id: None,
            message: format!(
                "fast PNG compression {reason}; the slower compact one was used, with the same pixels"
            ),
        };
        push_diagnostic_dedup_into(diagnostics, diagnostic);
    }
    encode_with(PngCompression::Compact, rgba, budget, usize::MAX)?
        .ok_or_else(|| DesignError::Internal("PNG output length overflow".to_owned()))
}

/// The file, or `None` once it is longer than `max_len`.
fn encode_with(
    codec: PngCompression,
    rgba: &RgbaImage,
    budget: &RequestMemoryBudget,
    max_len: usize,
) -> DesignResult<Option<(Vec<u8>, MemoryReservation)>> {
    let row_bytes = (rgba.width as usize).saturating_mul(4);
    let _scratch = budget.try_reserve(codec.scratch_bytes(row_bytes))?;
    let stopped = Cell::new(false);
    let mut sink = BudgetedVecWriter::new(budget, max_len, &stopped)?;
    let encoded: Result<(), png::EncodingError> = (|| {
        let mut encoder = png::Encoder::new(&mut sink, rgba.width, rgba.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(codec.compression());
        encoder.set_filter(png::Filter::Paeth);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer_with_size(PngCompression::STREAM_CHUNK)?;
        for part in rgba.pixels.chunks(PngCompression::STREAM_CHUNK) {
            if stopped.get() {
                return Ok(());
            }
            stream.write_all(part)?;
        }
        stream.finish()?;
        writer.finish()
    })();
    match sink.refusal {
        Some(Refusal::Budget(error)) => return Err(error),
        Some(Refusal::TooLong) => return Ok(None),
        None => {}
    }
    encoded.map_err(|error| DesignError::Render(format!("png encoding failed: {error}")))?;
    Ok(Some((sink.buf, sink.res)))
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

pub(super) fn straight_image(
    canvas: Pixmap,
    canvas_res: MemoryReservation,
    rounding: FigmaRounding,
) -> RgbaImage {
    let (width, height) = (canvas.width(), canvas.height());
    let mut pixels = canvas.take();
    unpremultiply_pixels(&mut pixels, rounding);
    RgbaImage {
        width,
        height,
        pixels,
        budget_guard: ReservationHandle::from_reservation(canvas_res),
    }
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

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;
