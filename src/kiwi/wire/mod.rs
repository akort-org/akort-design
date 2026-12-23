pub mod compress;
#[allow(
    dead_code,
    reason = "wave 2 lane B4 connects the scoped import and removes this"
)]
pub(crate) mod stream_read;
pub mod zip;
pub(crate) mod zip_dir;
pub mod zstd_preflight;

use crate::error::{DesignError, DesignResult};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

pub use compress::{
    DEFLATE_ENCODE_SCRATCH_BYTES, DEFLATE_INFLATE_SCRATCH_BYTES, ZSTD_BLOCK_SCRATCH_BYTES,
    ZSTD_MAX_BLOCK_SIZE, ZSTD_READ_CHUNK_BYTES, compress_raw_deflate,
    compress_raw_deflate_with_budget, decompress_raw_deflate, decompress_raw_deflate_with_budget,
    decompress_raw_deflate_with_limits, decompress_zstd, decompress_zstd_with_budget,
    decompress_zstd_with_limits, validate_zstd_frame_header, zstd_decoder_peak_bytes,
};
use compress::{
    clone_slice_budgeted, decompress_raw_deflate_into_reservation, decompress_zstd_into_reservation,
};
pub(crate) use compress::{
    compress_raw_deflate_into_reservation, finalize_budgeted_vec, reserve_additional,
};
pub(crate) use zip::{
    DeflatedEntry, ZIP_EOCD_BYTES, ZipStreamWriter, read_stream_budgeted, zip_entry_framing_bytes,
};
pub use zip::{
    ZipWriteEntry, read_zip_archive, read_zip_archive_with_budget, read_zip_archive_with_limits,
    write_zip_archive, write_zip_archive_with_budget, write_zip_archive_with_budget_and_limit,
    write_zip_archive_with_limits,
};
pub use zstd_preflight::{ZstdFrameBlockSummary, preflight_zstd_frame_blocks};

pub const FIG_KIWI_DEFAULT_VERSION: u32 = 101;
pub const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
pub const ZIP_LOCAL_HEADER_MAGIC: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

fn codec_err(msg: &str) -> DesignError {
    DesignError::Codec(msg.to_owned())
}

fn budget_overflow(budget: &RequestMemoryBudget) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FigContainerKind {
    #[default]
    Design,
    Board,
    Slides,
}

impl FigContainerKind {
    pub fn from_magic(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 8 {
            return None;
        }
        match &bytes[..8] {
            b"fig-kiwi" => Some(Self::Design),
            b"fig-jam." => Some(Self::Board),
            b"fig-deck" => Some(Self::Slides),
            _ => None,
        }
    }

    pub fn magic_bytes(self) -> &'static [u8; 8] {
        match self {
            Self::Design => b"fig-kiwi",
            Self::Board => b"fig-jam.",
            Self::Slides => b"fig-deck",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FigContainer {
    pub kind: FigContainerKind,
    pub version: u32,
    pub schema_deflated: Vec<u8>,
    pub schema_raw: Vec<u8>,
    pub data_raw: Vec<u8>,
    pub extra_chunks: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    pub fn as_slice(&self) -> &'a [u8] {
        self.data
    }
    pub fn offset(&self) -> usize {
        self.pos
    }
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    pub fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    pub fn skip_bytes(&mut self, n: usize) -> DesignResult<()> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| codec_err("Kiwi skip length overflow"))?;
        if end > self.data.len() {
            return Err(DesignError::Codec(format!(
                "truncated Kiwi byte buffer: skip {n} bytes, {} remaining",
                self.remaining()
            )));
        }
        self.pos = end;
        Ok(())
    }

    pub fn read_byte(&mut self) -> DesignResult<u8> {
        let &b = self
            .data
            .get(self.pos)
            .ok_or_else(|| codec_err("unexpected end of Kiwi byte buffer"))?;
        self.pos += 1;
        Ok(b)
    }

    pub fn read_bool(&mut self) -> DesignResult<bool> {
        Ok(self.read_byte()? != 0)
    }

    pub fn read_var_uint(&mut self) -> DesignResult<u32> {
        let (mut value, mut shift) = (0_u32, 0_u32);
        for _ in 0..5 {
            let b = self.read_byte()?;
            if shift == 28 && b >= 0x10 {
                return Err(codec_err("Kiwi varuint32 overflow"));
            }
            value |= u32::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err(codec_err("unterminated Kiwi varuint32"))
    }

    pub fn read_var_int(&mut self) -> DesignResult<i32> {
        let v = self.read_var_uint()?;
        Ok(if (v & 1) != 0 {
            !(v >> 1) as i32
        } else {
            (v >> 1) as i32
        })
    }

    pub fn read_var_uint64(&mut self) -> DesignResult<u64> {
        let (mut value, mut shift) = (0_u64, 0_u32);
        loop {
            let b = self.read_byte()?;
            if shift == 56 {
                return Ok(value | (u64::from(b) << 56));
            }
            value |= u64::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    pub fn read_var_int64(&mut self) -> DesignResult<i64> {
        let v = self.read_var_uint64()?;
        Ok(if (v & 1) != 0 {
            !(v >> 1) as i64
        } else {
            (v >> 1) as i64
        })
    }

    pub fn read_var_float(&mut self) -> DesignResult<f32> {
        let first = self.read_byte()?;
        if first == 0 {
            return Ok(0.0);
        }
        let rotated = u32::from_le_bytes([
            first,
            self.read_byte()?,
            self.read_byte()?,
            self.read_byte()?,
        ]);
        Ok(f32::from_bits(rotated.rotate_right(9)))
    }

    pub fn read_str(&mut self) -> DesignResult<&'a str> {
        let rest = &self.data[self.pos..];
        let nul_rel = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| codec_err("unterminated string in Kiwi stream"))?;
        let slice = &rest[..nul_rel];
        self.pos += nul_rel + 1;
        std::str::from_utf8(slice).map_err(|err| {
            DesignError::Codec(format!("invalid UTF-8 string in Kiwi stream: {err}"))
        })
    }

    pub fn read_string(&mut self) -> DesignResult<String> {
        self.read_str().map(str::to_owned)
    }

    pub fn read_byte_slice(&mut self) -> DesignResult<&'a [u8]> {
        let len = self.read_var_uint()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| codec_err("Kiwi byte array length overflow"))?;
        if end > self.data.len() {
            return Err(DesignError::Codec(format!(
                "truncated Kiwi byte array: declared {len} bytes, {} remaining",
                self.remaining()
            )));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub fn read_byte_array(&mut self) -> DesignResult<Vec<u8>> {
        self.read_byte_slice().map(<[u8]>::to_vec)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ByteWriter {
    buf: Vec<u8>,
}

impl ByteWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }
    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }
    pub fn reserve_exact(&mut self, additional: usize) {
        self.buf.reserve_exact(additional);
    }
    pub fn write_raw_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }
    pub fn clear(&mut self) {
        self.buf.clear();
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn write_byte(&mut self, value: u8) {
        self.buf.push(value);
    }
    pub fn write_bool(&mut self, value: bool) {
        self.buf.push(u8::from(value));
    }

    pub fn write_var_uint(&mut self, mut value: u32) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                self.buf.push(byte);
                break;
            }
            self.buf.push(byte | 0x80);
        }
    }

    pub fn write_var_int(&mut self, value: i32) {
        self.write_var_uint(((value << 1) ^ (value >> 31)) as u32);
    }

    pub fn write_var_uint64(&mut self, mut value: u64) {
        for _ in 0..8 {
            if value <= 0x7f {
                break;
            }
            self.buf.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        self.buf.push(value as u8);
    }

    pub fn write_var_int64(&mut self, value: i64) {
        self.write_var_uint64(((value << 1) ^ (value >> 63)) as u64);
    }

    pub fn write_var_float(&mut self, value: f32) {
        let rotated = value.to_bits().rotate_left(9);
        if (rotated & 0xff) == 0 {
            self.buf.push(0);
        } else {
            self.buf.extend_from_slice(&rotated.to_le_bytes());
        }
    }

    pub fn write_string(&mut self, value: &str) -> DesignResult<()> {
        if value.as_bytes().contains(&0) {
            return Err(codec_err("cannot encode Kiwi string containing NUL byte"));
        }
        self.buf.extend_from_slice(value.as_bytes());
        self.buf.push(0);
        Ok(())
    }

    pub fn write_byte_array(&mut self, bytes: &[u8]) -> DesignResult<()> {
        let len = u32::try_from(bytes.len())
            .map_err(|_| codec_err("Kiwi byte array exceeds u32::MAX"))?;
        self.write_var_uint(len);
        self.buf.extend_from_slice(bytes);
        Ok(())
    }
}

pub fn is_zstd_compressed(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == ZSTD_MAGIC
}

pub fn is_zip_archive(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == ZIP_LOCAL_HEADER_MAGIC
}

/// The chunks of a container, still compressed; `extra` holds the later ones with their length prefixes.
struct ContainerChunks<'a> {
    kind: FigContainerKind,
    version: u32,
    schema: &'a [u8],
    data: &'a [u8],
    extra: &'a [u8],
    chunk_count: usize,
}

fn split_container_chunks<'a>(
    bytes: &'a [u8],
    limits: &DesignLimits,
) -> DesignResult<ContainerChunks<'a>> {
    if bytes.len() > limits.max_fig_input_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: bytes.len() as u64,
            max: limits.max_fig_input_bytes as u64,
        });
    }
    if bytes.len() < 12 {
        return Err(codec_err("fig-kiwi container shorter than 12-byte header"));
    }
    let kind = FigContainerKind::from_magic(bytes)
        .ok_or_else(|| codec_err("invalid fig-kiwi container magic"))?;
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let (mut offset, mut chunk_count, mut extra_offset) = (12_usize, 0_usize, bytes.len());
    let (mut schema_range, mut data_range) = (None, None);
    while offset < bytes.len() {
        if offset + 4 > bytes.len() {
            return Err(codec_err("truncated chunk length in fig-kiwi container"));
        }
        let len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        offset += 4;
        let end = offset
            .checked_add(len)
            .ok_or_else(|| codec_err("fig-kiwi chunk length overflow"))?;
        if end > bytes.len() {
            return Err(DesignError::Codec(format!(
                "truncated fig-kiwi chunk: declared {len} bytes, {} remaining",
                bytes.len() - offset
            )));
        }
        if chunk_count == 0 {
            schema_range = Some((offset, end));
        } else if chunk_count == 1 {
            data_range = Some((offset, end));
            extra_offset = end;
        }
        chunk_count += 1;
        offset = end;
    }
    let (Some((schema_start, schema_end)), Some((data_start, data_end))) =
        (schema_range, data_range)
    else {
        return Err(DesignError::Codec(format!(
            "fig-kiwi container requires at least 2 chunks, found {chunk_count}"
        )));
    };
    Ok(ContainerChunks {
        kind,
        version,
        schema: &bytes[schema_start..schema_end],
        data: &bytes[data_start..data_end],
        extra: &bytes[extra_offset..],
        chunk_count,
    })
}

pub fn decode_fig_container_with_limits(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(FigContainer, MemoryReservation)> {
    let ContainerChunks {
        kind,
        version,
        schema: schema_chunk,
        data: data_chunk,
        extra,
        chunk_count,
    } = split_container_chunks(bytes, limits)?;
    let mut reservation = budget.try_reserve(0)?;
    let schema_deflated = clone_slice_budgeted(schema_chunk, budget, &mut reservation)?;
    let schema_raw = decompress_raw_deflate_into_reservation(
        schema_chunk,
        limits.max_kiwi_decompressed_bytes,
        "MAX_KIWI_DECOMPRESSED_BYTES",
        budget,
        &mut reservation,
    )?;
    let data_raw = if is_zstd_compressed(data_chunk) {
        decompress_zstd_into_reservation(
            data_chunk,
            limits.max_zstd_window_bytes,
            limits.max_kiwi_decompressed_bytes,
            budget,
            &mut reservation,
        )?
    } else {
        decompress_raw_deflate_into_reservation(
            data_chunk,
            limits.max_kiwi_decompressed_bytes,
            "MAX_KIWI_DECOMPRESSED_BYTES",
            budget,
            &mut reservation,
        )?
    };
    let extra_count = chunk_count.saturating_sub(2);
    let mut extra_chunks = Vec::new();
    if extra_count > 0 {
        let header_bytes = extra_count
            .checked_mul(std::mem::size_of::<Vec<u8>>())
            .ok_or_else(|| budget_overflow(budget))?;
        reserve_additional(budget, &mut reservation, header_bytes)?;
        extra_chunks.reserve_exact(extra_count);
        if extra_chunks.capacity() > extra_count {
            let extra_hdr = (extra_chunks.capacity() - extra_count)
                .checked_mul(std::mem::size_of::<Vec<u8>>())
                .ok_or_else(|| budget_overflow(budget))?;
            reserve_additional(budget, &mut reservation, extra_hdr)?;
        }
    }
    let mut cursor = 0_usize;
    while cursor < extra.len() {
        let len = u32::from_le_bytes([
            extra[cursor],
            extra[cursor + 1],
            extra[cursor + 2],
            extra[cursor + 3],
        ]) as usize;
        cursor += 4;
        let end = cursor + len;
        extra_chunks.push(clone_slice_budgeted(
            &extra[cursor..end],
            budget,
            &mut reservation,
        )?);
        cursor = end;
    }
    Ok((
        FigContainer {
            kind,
            version,
            schema_deflated,
            schema_raw,
            data_raw,
            extra_chunks,
        },
        reservation,
    ))
}

pub fn decode_fig_container_with_budget(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(FigContainer, MemoryReservation)> {
    decode_fig_container_with_limits(bytes, budget, &DesignLimits::default())
}

pub fn decode_fig_container(bytes: &[u8]) -> DesignResult<FigContainer> {
    let budget = RequestMemoryBudget::default();
    let (container, _reservation) = decode_fig_container_with_budget(bytes, &budget)?;
    Ok(container)
}

pub fn encode_fig_container_with_budget(
    kind: FigContainerKind,
    version: u32,
    schema_raw: &[u8],
    data_raw: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let mut reservation = budget.try_reserve(0)?;
    let schema_deflated =
        compress_raw_deflate_into_reservation(schema_raw, budget, &mut reservation)?;
    let data_deflated = compress_raw_deflate_into_reservation(data_raw, budget, &mut reservation)?;
    let schema_len = u32::try_from(schema_deflated.len())
        .map_err(|_| codec_err("compressed schema chunk exceeds u32::MAX"))?;
    let data_len = u32::try_from(data_deflated.len())
        .map_err(|_| codec_err("compressed data chunk exceeds u32::MAX"))?;
    let total_len = 16_usize
        .checked_add(schema_deflated.len())
        .and_then(|v| v.checked_add(4))
        .and_then(|v| v.checked_add(data_deflated.len()))
        .ok_or_else(|| budget_overflow(budget))?;
    reserve_additional(budget, &mut reservation, total_len)?;
    let mut out = Vec::new();
    out.reserve_exact(total_len);
    if out.capacity() > total_len {
        reserve_additional(budget, &mut reservation, out.capacity() - total_len)?;
    }
    out.extend_from_slice(kind.magic_bytes());
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&schema_len.to_le_bytes());
    out.extend_from_slice(&schema_deflated);
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&data_deflated);
    Ok(out)
}

pub fn encode_fig_container(
    kind: FigContainerKind,
    version: u32,
    schema_raw: &[u8],
    data_raw: &[u8],
) -> DesignResult<Vec<u8>> {
    encode_fig_container_with_budget(
        kind,
        version,
        schema_raw,
        data_raw,
        &RequestMemoryBudget::default(),
    )
}
