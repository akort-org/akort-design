//! Streaming PNG decode with power-of-two box reduction, bounded by the request memory budget.

use std::io::{self, BufRead, ErrorKind, Read, Seek, SeekFrom};

use sha2::{Digest, Sha256};
use tiny_skia::ColorU8;

use super::png_budget::{enforce_budget_ceiling, limit_err, val_err};
use super::store::normalize_asset_hash;
use crate::error::{DesignError, DesignResult};
use crate::fs_section::design_from_io;
use crate::ir::{AssetSnapshot, AssetStream, CapabilityDiagnostic};
use crate::limits::{
    DesignLimits, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MemoryReservation, RequestMemoryBudget,
};

pub const IMAGE_DECODE_REDUCED_CODE: &str = "ImageDecodeReduced";

const INPUT_BUFFER_BYTES: usize = 64 * 1024;
/// Covers the inflate tables, palette and small header chunks held inside `png`.
const DECODER_STATE_BYTES: usize = 64 * 1024;
/// Largest `eXIf` payload tolerated; text and iCCP chunks are skipped without buffering.
const PNG_METADATA_BYTES: usize = 512 * 1024;
/// `png` also lets metadata use the allowance meant for one output row, at most 16-bit RGBA.
const MAX_BUFFERED_CHUNK_BYTES: usize = PNG_METADATA_BYTES + MAX_IMAGE_EDGE as usize * 8;
/// The only chunk without a small fixed size that `png` buffers while text and iCCP are ignored.
const BUFFERED_CHUNK: [u8; 4] = *b"eXIf";
/// Growing the chunk buffer holds `n + 2n` bytes; a finished chunk holds that buffer and a clone.
const BUFFERED_CHUNK_COPIES: usize = 3;
const PNG_SIGNATURE_BYTES: u64 = 8;
const CHUNK_CRC_BYTES: u64 = 4;
const SHIFT_BACK_BYTES: usize = 128 * 1024;
const INFLATE_LOOKBACK_BYTES: usize = 32 * 1024;
const INFLATE_GROWTH_BYTES: usize = 8 * 1024;

/// Source and output size of one decoded image; `factor` is the box edge in source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageReduction {
    pub source: (u32, u32),
    pub reduced: (u32, u32),
    pub factor: u32,
}

impl ImageReduction {
    pub fn diagnostic(&self, asset_hash: &str, node_id: Option<&str>) -> CapabilityDiagnostic {
        let ((source_w, source_h), (reduced_w, reduced_h)) = (self.source, self.reduced);
        CapabilityDiagnostic {
            code: IMAGE_DECODE_REDUCED_CODE.to_owned(),
            node_id: node_id.map(str::to_owned),
            message: format!(
                "image asset `{asset_hash}` is {source_w}x{source_h} and was decoded at {reduced_w}x{reduced_h} (reduced by a factor of {}) to fit the decoded image limit",
                self.factor
            ),
        }
    }

    /// Smallest power-of-two factor whose RGBA8 output fits `max_bytes`.
    fn fitting(source: (u32, u32), max_bytes: usize) -> DesignResult<Self> {
        let (width, height) = source;
        let mut factor = 1_u32;
        loop {
            let reduced = (width.div_ceil(factor), height.div_ceil(factor));
            if rgba_bytes(reduced) <= max_bytes as u64 {
                return Ok(Self {
                    source,
                    reduced,
                    factor,
                });
            }
            if reduced == (1, 1) {
                return Err(decoded_limit_err(source, max_bytes));
            }
            factor *= 2;
        }
    }
}

/// One decoded PNG: premultiplied RGBA8 in tight rows, charged to `reservation`.
#[derive(Debug)]
pub struct StreamedPng {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub reduction: Option<ImageReduction>,
    pub reservation: MemoryReservation,
}

/// Decodes a non-interlaced PNG, box-reducing it when full size exceeds the decoded cap.
pub fn decode_png_stream(
    stream: AssetStream<'_>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<StreamedPng> {
    let (_, output) = stream_png(
        stream,
        limits,
        budget,
        "MAX_IMAGE_EDGE",
        |plan| ReducedPixels::new(plan, budget),
        ReducedPixels::push_row,
    )?;
    output.finish()
}

/// Hands every row of a non-interlaced PNG to `on_row` as straight RGBA8; the first error of `on_row` is returned.
pub(crate) fn stream_png_rows(
    stream: AssetStream<'_>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
    on_row: &mut dyn FnMut(&[u8]) -> DesignResult<()>,
) -> DesignResult<()> {
    struct Rows {
        rgba: Vec<u8>,
        failure: Option<DesignError>,
        _reservation: MemoryReservation,
    }
    let start = |plan: ImageReduction| {
        let row_bytes = plan.source.0 as usize * 4;
        Ok(Rows {
            _reservation: budget.try_reserve(row_bytes)?,
            rgba: Vec::with_capacity(row_bytes),
            failure: None,
        })
    };
    let push = |rows: &mut Rows, row: &[u8], layout: RowLayout| {
        if rows.failure.is_some() {
            return;
        }
        rows.rgba.clear();
        let pixels = row.chunks_exact(layout.pixel_bytes());
        rows.rgba
            .extend(pixels.flat_map(|pixel| layout.rgba8(pixel)));
        rows.failure = on_row(&rows.rgba).err();
    };
    let (_, rows) = stream_png(stream, limits, budget, "MAX_IMAGE_EDGE", start, push)?;
    rows.failure.map_or(Ok(()), Err)
}

/// Checks every row and the SHA-256 of a PNG without holding its pixels.
pub fn verify_png_stream(
    stream: AssetStream<'_>,
    expected_sha256: Option<&str>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<AssetSnapshot> {
    ensure_sha256_format(expected_sha256)?;
    let AssetStream { byte_len, reader } = stream;
    let snapshot_len = usize::try_from(byte_len)
        .map_err(|_| limit_err("max_project_total_bytes", byte_len, usize::MAX as u64))?;
    let mut hasher = Sha256::new();
    let hashing = AssetStream {
        byte_len,
        reader: Box::new(HashingReader {
            inner: reader,
            hasher: &mut hasher,
        }),
    };
    let (plan, ()) = stream_png(
        hashing,
        limits,
        budget,
        "max_image_edge",
        |_| Ok(()),
        |_, _, _| {},
    )?;
    let sha256 = hex::encode(hasher.finalize());
    ensure_sha256_matches(expected_sha256, &sha256)?;
    // No reduction diagnostic: the stored blob is unchanged and the renderer reports its own reduction.
    Ok(AssetSnapshot {
        sha256,
        ext: "png".to_owned(),
        width: Some(plan.source.0),
        height: Some(plan.source.1),
        byte_len: snapshot_len,
    })
}

pub(super) fn ensure_sha256_format(expected: Option<&str>) -> DesignResult<()> {
    match expected {
        Some(expected) if normalize_asset_hash(expected).as_deref() != Some(expected) => {
            Err(val_err(format!(
                "invalid expected SHA-256 digest `{expected}`: expected 64 lowercase hex characters"
            )))
        }
        _ => Ok(()),
    }
}

pub(super) fn ensure_sha256_matches(expected: Option<&str>, computed: &str) -> DesignResult<()> {
    match expected {
        Some(expected) if expected != computed => Err(val_err(format!(
            "asset SHA-256 mismatch: expected `{expected}`, computed `{computed}`"
        ))),
        _ => Ok(()),
    }
}

fn rgba_bytes((width, height): (u32, u32)) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4)
}

fn decoded_limit_err(source: (u32, u32), max_bytes: usize) -> DesignError {
    limit_err(
        "MAX_IMAGE_DECODED_BYTES",
        rgba_bytes(source),
        max_bytes as u64,
    )
}

fn png_err(err: png::DecodingError) -> DesignError {
    match err {
        png::DecodingError::LimitsExceeded => {
            limit_err("PNG_METADATA_BYTES", u64::MAX, PNG_METADATA_BYTES as u64)
        }
        other => val_err(format!("PNG decode failed: {other}")),
    }
}

/// Runs `on_row` for every row, then requires the declared length and a clean end of stream.
/// Like the in-memory path, it ignores whatever follows the image data.
fn stream_png<S>(
    stream: AssetStream<'_>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
    edge_limit: &'static str,
    start: impl FnOnce(ImageReduction) -> DesignResult<S>,
    on_row: impl FnMut(&mut S, &[u8], RowLayout),
) -> DesignResult<(ImageReduction, S)> {
    enforce_budget_ceiling(budget)?;
    if stream.byte_len == 0 {
        return Err(val_err("PNG data is empty"));
    }
    let buffer_len = usize::try_from(stream.byte_len)
        .unwrap_or(usize::MAX)
        .min(INPUT_BUFFER_BYTES);
    let mut scratch = budget.try_reserve(buffer_len + DECODER_STATE_BYTES)?;
    let mut input = StreamInput::new(stream, buffer_len, budget)?;
    let decoded = decode_rows(&mut input, limits, &mut scratch, edge_limit, start, on_row)
        .and_then(|done| input.drain().map(|()| done));
    // The source's own error wins over whatever `png` made of the interrupted input.
    match input.failure.take() {
        Some(failure) => Err(failure),
        None => decoded,
    }
}

fn decode_rows<S>(
    input: &mut StreamInput<'_>,
    limits: &DesignLimits,
    scratch: &mut MemoryReservation,
    edge_limit: &'static str,
    start: impl FnOnce(ImageReduction) -> DesignResult<S>,
    mut on_row: impl FnMut(&mut S, &[u8], RowLayout),
) -> DesignResult<(ImageReduction, S)> {
    let metadata_bytes = usize::try_from(input.byte_len)
        .unwrap_or(usize::MAX)
        .saturating_mul(2)
        .min(PNG_METADATA_BYTES);
    let mut options = png::DecodeOptions::default();
    options.set_ignore_text_chunk(true);
    options.set_ignore_iccp_chunk(true);
    let mut decoder = png::Decoder::new_with_options(input, options);
    // IHDR fits the decoder's fixed chunk buffer, so nothing may grow before the scratch is charged.
    decoder.set_limits(png::Limits { bytes: 0 });

    let header = PngHeader::from_info(decoder.read_header_info().map_err(png_err)?);
    let plan = header.plan(limits, edge_limit)?;
    let png_limit = metadata_bytes + header.max_expanded_row_bytes();
    scratch.resize(scratch.bytes() + header.row_scratch_bytes())?;
    let mut sink = start(plan)?;

    decoder.set_limits(png::Limits { bytes: png_limit });
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(png_err)?;
    let layout = RowLayout::new(reader.output_color_type())?;
    let row_bytes = plan.source.0 as usize * layout.pixel_bytes();
    for _ in 0..plan.source.1 {
        let row = reader
            .next_row()
            .map_err(png_err)?
            .ok_or_else(|| val_err("PNG decode failed: missing image rows"))?;
        if row.data().len() != row_bytes {
            return Err(val_err(format!(
                "PNG decode failed: row has {} bytes, expected {row_bytes}",
                row.data().len()
            )));
        }
        on_row(&mut sink, row.data(), layout);
    }
    if reader.next_row().map_err(png_err)?.is_some() {
        return Err(val_err("PNG decode failed: more rows than IHDR declares"));
    }
    Ok((plan, sink))
}

#[derive(Clone, Copy)]
struct PngHeader {
    size: (u32, u32),
    color: png::ColorType,
    depth: png::BitDepth,
    interlaced: bool,
}

impl PngHeader {
    fn from_info(info: &png::Info<'_>) -> Self {
        Self {
            size: (info.width, info.height),
            color: info.color_type,
            depth: info.bit_depth,
            interlaced: info.interlaced,
        }
    }

    fn plan(
        &self,
        limits: &DesignLimits,
        edge_limit: &'static str,
    ) -> DesignResult<ImageReduction> {
        let limits = limits.clamped_to_hard_ceilings();
        let max_edge = limits.max_image_edge.min(MAX_IMAGE_EDGE);
        let longest = self.size.0.max(self.size.1);
        if longest > max_edge {
            return Err(limit_err(
                edge_limit,
                u64::from(longest),
                u64::from(max_edge),
            ));
        }
        let max_bytes = limits.max_image_decoded_bytes.min(MAX_IMAGE_DECODED_BYTES);
        if self.interlaced {
            return Err(if rgba_bytes(self.size) > max_bytes as u64 {
                decoded_limit_err(self.size, max_bytes)
            } else {
                DesignError::UnsupportedFeature(
                    "interlaced (Adam7) PNG cannot be decoded as a stream".to_owned(),
                )
            });
        }
        ImageReduction::fitting(self.size, max_bytes)
    }

    fn raw_row_bytes(&self) -> usize {
        let bits = self.size.0 as usize * self.color.samples() * self.depth as usize;
        bits.div_ceil(8) + 1
    }

    /// Row size after EXPAND, assuming a tRNS chunk may add alpha.
    fn max_expanded_row_bytes(&self) -> usize {
        let samples = match self.color {
            png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb | png::ColorType::Indexed | png::ColorType::Rgba => 4,
        };
        let sample_bytes = if self.depth == png::BitDepth::Sixteen {
            2
        } else {
            1
        };
        self.size.0 as usize * samples * sample_bytes
    }

    fn row_scratch_bytes(&self) -> usize {
        let raw_row = self.raw_row_bytes();
        let shift_back = (raw_row * 4).next_multiple_of(64).max(SHIFT_BACK_BYTES);
        let window = shift_back + 2 * raw_row + INFLATE_LOOKBACK_BYTES + INFLATE_GROWTH_BYTES;
        let unfilter = window.min(raw_row * self.size.1 as usize + INFLATE_GROWTH_BYTES);
        // Growing a Vec holds the old and the doubled buffer; `MetadataCharge` covers metadata.
        3 * unfilter + 2 * raw_row + self.max_expanded_row_bytes()
    }
}

#[derive(Clone, Copy)]
struct RowLayout {
    samples: usize,
    wide: bool,
}

impl RowLayout {
    fn new((color, depth): (png::ColorType, png::BitDepth)) -> DesignResult<Self> {
        let wide = match (color, depth) {
            (png::ColorType::Indexed, _) => None,
            (_, png::BitDepth::Eight) => Some(false),
            (_, png::BitDepth::Sixteen) => Some(true),
            _ => None,
        };
        let wide = wide.ok_or_else(|| {
            DesignError::UnsupportedFeature(format!(
                "PNG decoder produced unexpanded {color:?} rows at {depth:?} bits"
            ))
        })?;
        Ok(Self {
            samples: color.samples(),
            wide,
        })
    }

    fn pixel_bytes(self) -> usize {
        self.samples * if self.wide { 2 } else { 1 }
    }

    fn rgba8(self, pixel: &[u8]) -> [u8; 4] {
        let sample = |index: usize| {
            if self.wide {
                narrow_sample(u16::from_be_bytes([pixel[2 * index], pixel[2 * index + 1]]))
            } else {
                pixel[index]
            }
        };
        match self.samples {
            1 => [sample(0), sample(0), sample(0), u8::MAX],
            2 => [sample(0), sample(0), sample(0), sample(1)],
            3 => [sample(0), sample(1), sample(2), u8::MAX],
            _ => [sample(0), sample(1), sample(2), sample(3)],
        }
    }
}

/// Same rounding as the `image` crate's 16-bit to 8-bit conversion.
fn narrow_sample(value: u16) -> u8 {
    ((u32::from(value) + 128) / 257) as u8
}

struct ReducedPixels {
    plan: ImageReduction,
    output_bytes: usize,
    pixels: Vec<u8>,
    /// Per output column: sums of c*a for r, g, b, then the sum of a.
    sums: Vec<[u64; 4]>,
    rows_in_band: usize,
    reservation: MemoryReservation,
}

impl ReducedPixels {
    fn new(plan: ImageReduction, budget: &RequestMemoryBudget) -> DesignResult<Self> {
        let output_bytes = plan.reduced.0 as usize * plan.reduced.1 as usize * 4;
        let columns = if plan.factor == 1 {
            0
        } else {
            plan.reduced.0 as usize
        };
        let sums_bytes = columns * std::mem::size_of::<[u64; 4]>();
        let reservation = budget.try_reserve(output_bytes + sums_bytes)?;
        Ok(Self {
            plan,
            output_bytes,
            pixels: Vec::with_capacity(output_bytes),
            sums: vec![[0; 4]; columns],
            rows_in_band: 0,
            reservation,
        })
    }

    fn push_row(&mut self, row: &[u8], layout: RowLayout) {
        let pixel_bytes = layout.pixel_bytes();
        let factor = self.plan.factor as usize;
        if factor == 1 {
            for pixel in row.chunks_exact(pixel_bytes) {
                let [r, g, b, a] = layout.rgba8(pixel);
                let pm = ColorU8::from_rgba(r, g, b, a).premultiply();
                self.pixels
                    .extend_from_slice(&[pm.red(), pm.green(), pm.blue(), pm.alpha()]);
            }
            return;
        }
        for (span, sum) in row.chunks(pixel_bytes * factor).zip(&mut self.sums) {
            for pixel in span.chunks_exact(pixel_bytes) {
                let [r, g, b, a] = layout.rgba8(pixel).map(u64::from);
                sum[0] += r * a;
                sum[1] += g * a;
                sum[2] += b * a;
                sum[3] += a;
            }
        }
        self.rows_in_band += 1;
        if self.rows_in_band == factor {
            self.flush_band();
        }
    }

    fn flush_band(&mut self) {
        let rows = std::mem::take(&mut self.rows_in_band);
        let (width, factor) = (self.plan.source.0 as usize, self.plan.factor as usize);
        for (column, sum) in self.sums.iter_mut().enumerate() {
            let covered = (rows * factor.min(width - column * factor)) as u64;
            let color_scale = covered * 255;
            let [r, g, b, a] = std::mem::take(sum);
            let color = |total: u64| ((total + color_scale / 2) / color_scale) as u8;
            let alpha = ((a + covered / 2) / covered) as u8;
            self.pixels
                .extend_from_slice(&[color(r), color(g), color(b), alpha]);
        }
    }

    fn finish(mut self) -> DesignResult<StreamedPng> {
        if self.rows_in_band > 0 {
            self.flush_band();
        }
        let Self {
            plan,
            output_bytes,
            pixels,
            sums,
            mut reservation,
            ..
        } = self;
        drop(sums);
        if pixels.len() != output_bytes {
            return Err(DesignError::Internal(format!(
                "reduced PNG has {} bytes, expected {output_bytes}",
                pixels.len()
            )));
        }
        reservation.resize(pixels.capacity())?;
        Ok(StreamedPng {
            width: plan.reduced.0,
            height: plan.reduced.1,
            pixels,
            reduction: (plan.factor > 1).then_some(plan),
            reservation,
        })
    }
}

struct HashingReader<'h, 'a> {
    inner: Box<dyn Read + Send + 'a>,
    hasher: &'h mut Sha256,
}

impl Read for HashingReader<'_, '_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(out)?;
        self.hasher.update(&out[..count]);
        Ok(count)
    }
}

/// Follows the chunk framing the decoder consumes and charges a chunk before its data is handed out.
struct MetadataCharge {
    reservation: MemoryReservation,
    max_chunk_bytes: usize,
    header: [u8; 8],
    header_len: usize,
    /// Bytes up to the next chunk header, CRC included.
    skip: u64,
}

impl MetadataCharge {
    fn new(byte_len: u64, budget: &RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            reservation: budget.try_reserve(0)?,
            max_chunk_bytes: usize::try_from(byte_len)
                .unwrap_or(usize::MAX)
                .min(MAX_BUFFERED_CHUNK_BYTES),
            header: [0; 8],
            header_len: 0,
            skip: PNG_SIGNATURE_BYTES,
        })
    }

    fn follow(&mut self, mut consumed: &[u8]) -> DesignResult<()> {
        while !consumed.is_empty() {
            if self.skip > 0 {
                let count = usize::try_from(self.skip)
                    .unwrap_or(usize::MAX)
                    .min(consumed.len());
                self.skip -= count as u64;
                consumed = &consumed[count..];
                continue;
            }
            let count = consumed.len().min(self.header.len() - self.header_len);
            self.header[self.header_len..][..count].copy_from_slice(&consumed[..count]);
            self.header_len += count;
            consumed = &consumed[count..];
            if self.header_len == self.header.len() {
                self.header_len = 0;
                self.start_chunk()?;
            }
        }
        Ok(())
    }

    fn start_chunk(&mut self) -> DesignResult<()> {
        let [l0, l1, l2, l3, kind @ ..] = self.header;
        let len = u32::from_be_bytes([l0, l1, l2, l3]);
        self.skip = u64::from(len) + CHUNK_CRC_BYTES;
        if kind != BUFFERED_CHUNK {
            return Ok(());
        }
        // `png` never holds more than its limit, whatever length the chunk claims.
        let held = BUFFERED_CHUNK_COPIES * (len as usize).min(self.max_chunk_bytes);
        let most = BUFFERED_CHUNK_COPIES * self.max_chunk_bytes;
        self.reservation
            .resize((self.reservation.bytes() + held).min(most))
    }
}

/// Forward-only buffered view of an `AssetStream` that enforces its length and remembers its error.
struct StreamInput<'a> {
    reader: Box<dyn Read + Send + 'a>,
    byte_len: u64,
    taken: u64,
    buffer: Vec<u8>,
    pos: usize,
    filled: usize,
    at_end: bool,
    failure: Option<DesignError>,
    metadata: MetadataCharge,
}

impl<'a> StreamInput<'a> {
    fn new(
        stream: AssetStream<'a>,
        buffer_len: usize,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        Ok(Self {
            metadata: MetadataCharge::new(stream.byte_len, budget)?,
            reader: stream.reader,
            byte_len: stream.byte_len,
            taken: 0,
            buffer: vec![0; buffer_len],
            pos: 0,
            filled: 0,
            at_end: false,
            failure: None,
        })
    }

    fn refill(&mut self) -> DesignResult<()> {
        let wanted = usize::try_from(self.byte_len - self.taken)
            .unwrap_or(usize::MAX)
            .min(self.buffer.len());
        // At `byte_len` one more read must return 0: sources report CRC and size errors only there.
        let target = &mut self.buffer[..wanted.max(1)];
        let count = loop {
            match self.reader.read(target) {
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                result => break result.map_err(design_from_io)?,
            }
        };
        match (wanted, count) {
            (0, 0) => self.at_end = true,
            (0, _) => {
                return Err(val_err(format!(
                    "PNG stream is longer than its declared {} bytes",
                    self.byte_len
                )));
            }
            (_, 0) => {
                return Err(val_err(format!(
                    "PNG stream ended after {} of {} bytes",
                    self.taken, self.byte_len
                )));
            }
            _ => {
                self.taken += count as u64;
                self.pos = 0;
                self.filled = count;
            }
        }
        Ok(())
    }

    /// Reads the rest of the source, which may report its own checksum errors only at the end.
    fn drain(&mut self) -> DesignResult<()> {
        loop {
            if self.fill_buf()?.is_empty() {
                return Ok(());
            }
            // Not `consume`: the decoder is done, so these bytes may be anything and are not buffered.
            self.pos = self.filled;
        }
    }
}

impl Read for StreamInput<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let count = available.len().min(out.len());
        out[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

impl BufRead for StreamInput<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos == self.filled && !self.at_end && self.failure.is_none() {
            self.failure = self.refill().err();
        }
        if self.failure.is_some() {
            return Err(io::Error::other("image stream failed"));
        }
        Ok(&self.buffer[self.pos..self.filled])
    }

    fn consume(&mut self, amount: usize) {
        let end = (self.pos + amount).min(self.filled);
        let followed = self.metadata.follow(&self.buffer[self.pos..end]);
        self.pos = end;
        if let Err(err) = followed {
            self.failure.get_or_insert(err);
        }
    }
}

/// `png` requires this bound but never seeks.
impl Seek for StreamInput<'_> {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "PNG streams cannot seek",
        ))
    }
}
