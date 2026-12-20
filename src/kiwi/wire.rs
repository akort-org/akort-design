use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use ruzstd::decoding::StreamingDecoder;

use crate::error::{DesignError, DesignResult};
use crate::limits::{
    MAX_FIG_INPUT_BYTES, MAX_KIWI_DECOMPRESSED_BYTES, MAX_ZIP_ENTRIES, MAX_ZIP_UNCOMPRESSED_BYTES,
    MAX_ZSTD_WINDOW_BYTES, MemoryReservation, RequestMemoryBudget,
};

pub const FIG_KIWI_DEFAULT_VERSION: u32 = 101;
pub const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
pub const ZIP_LOCAL_HEADER_MAGIC: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

const ZIP_LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_METHOD_STORE: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_FLAG_ENCRYPTED: u16 = 0x0001;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_VERSION_20: u16 = 20;
const FIXED_DOS_TIME: u16 = 0x0000;
const FIXED_DOS_DATE: u16 = 0x0021;
const ZSTD_SKIPPABLE_MIN: u32 = 0x184d_2a50;
const ZSTD_SKIPPABLE_MAX: u32 = 0x184d_2a5f;
pub(crate) const ZIP_EOCD_BYTES: usize = 22;

pub(crate) fn zip_entry_framing_bytes(name_len: usize) -> Option<usize> {
    76_usize.checked_add(name_len.checked_mul(2)?)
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

    pub fn offset(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    pub fn read_byte(&mut self) -> DesignResult<u8> {
        let Some(&b) = self.data.get(self.pos) else {
            return Err(DesignError::Codec(
                "unexpected end of Kiwi byte buffer".to_owned(),
            ));
        };
        self.pos += 1;
        Ok(b)
    }

    pub fn read_bool(&mut self) -> DesignResult<bool> {
        Ok(self.read_byte()? != 0)
    }

    pub fn read_var_uint(&mut self) -> DesignResult<u32> {
        let mut value = 0_u32;
        let mut shift = 0_u32;
        for _ in 0..5 {
            let b = self.read_byte()?;
            if shift == 28 && b >= 0x10 {
                return Err(DesignError::Codec("Kiwi varuint32 overflow".to_owned()));
            }
            value |= u32::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err(DesignError::Codec("unterminated Kiwi varuint32".to_owned()))
    }

    pub fn read_var_int(&mut self) -> DesignResult<i32> {
        let v = self.read_var_uint()?;
        if (v & 1) != 0 {
            Ok(!(v >> 1) as i32)
        } else {
            Ok((v >> 1) as i32)
        }
    }

    pub fn read_var_uint64(&mut self) -> DesignResult<u64> {
        let mut value = 0_u64;
        let mut shift = 0_u32;
        loop {
            let b = self.read_byte()?;
            if shift == 56 {
                value |= u64::from(b) << 56;
                return Ok(value);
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
        if (v & 1) != 0 {
            Ok(!(v >> 1) as i64)
        } else {
            Ok((v >> 1) as i64)
        }
    }

    pub fn read_var_float(&mut self) -> DesignResult<f32> {
        let first = self.read_byte()?;
        if first == 0 {
            return Ok(0.0);
        }
        let b1 = self.read_byte()?;
        let b2 = self.read_byte()?;
        let b3 = self.read_byte()?;
        let rotated = u32::from_le_bytes([first, b1, b2, b3]);
        Ok(f32::from_bits(rotated.rotate_right(9)))
    }

    pub fn read_str(&mut self) -> DesignResult<&'a str> {
        let rest = &self.data[self.pos..];
        let Some(nul_rel) = rest.iter().position(|&b| b == 0) else {
            return Err(DesignError::Codec(
                "unterminated string in Kiwi stream".to_owned(),
            ));
        };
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
        let Some(end) = self.pos.checked_add(len) else {
            return Err(DesignError::Codec(
                "Kiwi byte array length overflow".to_owned(),
            ));
        };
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
        let encoded = ((value << 1) ^ (value >> 31)) as u32;
        self.write_var_uint(encoded);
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
        let encoded = ((value << 1) ^ (value >> 63)) as u64;
        self.write_var_uint64(encoded);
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
            return Err(DesignError::Codec(
                "cannot encode Kiwi string containing NUL byte".to_owned(),
            ));
        }
        self.buf.extend_from_slice(value.as_bytes());
        self.buf.push(0);
        Ok(())
    }

    pub fn write_byte_array(&mut self, bytes: &[u8]) -> DesignResult<()> {
        let len = u32::try_from(bytes.len())
            .map_err(|_| DesignError::Codec("Kiwi byte array exceeds u32::MAX".to_owned()))?;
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

struct BudgetedVecWriter<'a> {
    out: Vec<u8>,
    base: usize,
    budget: &'a RequestMemoryBudget,
    reservation: &'a mut MemoryReservation,
    limit_err: &'a mut Option<DesignError>,
}

impl Write for BudgetedVecWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.limit_err.is_some() {
            return Err(std::io::Error::other("request memory budget exceeded"));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        if let Err(err) = append_budgeted_chunk(
            &mut self.out,
            buf,
            self.budget.limit_bytes(),
            self.base,
            self.budget,
            self.reservation,
        ) {
            *self.limit_err = Some(err);
            return Err(std::io::Error::other("request memory budget exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn compress_raw_deflate_into_reservation(
    input: &[u8],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    let base = reservation.bytes();
    let mut limit_err: Option<DesignError> = None;
    let result = (|| -> DesignResult<Vec<u8>> {
        let mut encoder = DeflateEncoder::new(
            BudgetedVecWriter {
                out: Vec::new(),
                base,
                budget,
                reservation: &mut *reservation,
                limit_err: &mut limit_err,
            },
            Compression::new(6),
        );
        let write_res = encoder.write_all(input);
        if let Err(io_err) = write_res {
            drop(encoder);
            if let Some(err) = limit_err.take() {
                return Err(err);
            }
            return Err(DesignError::Codec(format!(
                "deflate compression failed: {io_err}"
            )));
        }
        let finished = encoder.finish().map(|writer| writer.out);
        let mut out = match finished {
            Ok(out) => out,
            Err(io_err) => {
                if let Some(err) = limit_err.take() {
                    return Err(err);
                }
                return Err(DesignError::Codec(format!(
                    "deflate finish failed: {io_err}"
                )));
            }
        };
        finalize_budgeted_vec(&mut out, base, budget, reservation)?;
        Ok(out)
    })();
    if result.is_err() {
        let _ = reservation.resize(base);
    }
    result
}

pub fn compress_raw_deflate(input: &[u8]) -> DesignResult<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    encoder
        .write_all(input)
        .map_err(|err| DesignError::Codec(format!("deflate compression failed: {err}")))?;
    encoder
        .finish()
        .map_err(|err| DesignError::Codec(format!("deflate finish failed: {err}")))
}

pub(crate) fn reserve_additional(
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
    additional: usize,
) -> DesignResult<()> {
    if additional == 0 {
        return Ok(());
    }
    let next = reservation
        .bytes()
        .checked_add(additional)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    reservation.resize(next)
}

fn clone_slice_budgeted(
    slice: &[u8],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    reserve_additional(budget, reservation, slice.len())?;
    let mut out = Vec::new();
    out.reserve_exact(slice.len());
    out.extend_from_slice(slice);
    if out.capacity() > slice.len() {
        reserve_additional(budget, reservation, out.capacity() - slice.len())?;
    }
    Ok(out)
}

fn append_budgeted_chunk(
    out: &mut Vec<u8>,
    chunk: &[u8],
    max_bytes: usize,
    base: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let next_len = out.len().saturating_add(chunk.len());
    if next_len > out.capacity() {
        let current_cap = out.capacity();
        let max_allowed_cap = max_bytes.min(current_cap.saturating_add(budget.remaining_bytes()));
        let mut target_cap = if next_len > max_allowed_cap {
            next_len
        } else {
            current_cap
                .saturating_mul(2)
                .max(next_len)
                .min(max_allowed_cap)
        };
        let next_reserved = base
            .checked_add(target_cap)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        if let Err(err) = reservation.resize(next_reserved) {
            if target_cap > next_len {
                let exact_reserved =
                    base.checked_add(next_len)
                        .ok_or(DesignError::LimitExceeded {
                            limit: "MAX_PEAK_REQUEST_BYTES",
                            actual: u64::MAX,
                            max: budget.limit_bytes() as u64,
                        })?;
                reservation.resize(exact_reserved)?;
                target_cap = next_len;
            } else {
                return Err(err);
            }
        }
        out.reserve_exact(target_cap.saturating_sub(out.len()));
        if out.capacity() > target_cap {
            let actual_reserved =
                base.checked_add(out.capacity())
                    .ok_or(DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: u64::MAX,
                        max: budget.limit_bytes() as u64,
                    })?;
            reservation.resize(actual_reserved)?;
        }
    }
    out.extend_from_slice(chunk);
    Ok(())
}

fn finalize_budgeted_vec(
    out: &mut Vec<u8>,
    base: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    out.shrink_to_fit();
    let final_reserved = base
        .checked_add(out.capacity())
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    reservation.resize(final_reserved)
}

fn decompress_raw_deflate_into_reservation(
    input: &[u8],
    max_bytes: usize,
    limit_name: &'static str,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    let base = reservation.bytes();
    let result = (|| -> DesignResult<Vec<u8>> {
        let mut decoder = DeflateDecoder::new(input);
        let mut out = Vec::new();
        let mut chunk = [0_u8; 16 * 1024];
        loop {
            let n = decoder.read(&mut chunk).map_err(|err| {
                DesignError::Codec(format!("deflate decompression failed: {err}"))
            })?;
            if n == 0 {
                break;
            }
            let next_len = out.len().saturating_add(n);
            if next_len > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: limit_name,
                    actual: next_len as u64,
                    max: max_bytes as u64,
                });
            }
            append_budgeted_chunk(&mut out, &chunk[..n], max_bytes, base, budget, reservation)?;
        }
        finalize_budgeted_vec(&mut out, base, budget, reservation)?;
        Ok(out)
    })();
    if result.is_err() {
        let _ = reservation.resize(base);
    }
    result
}

pub fn decompress_raw_deflate_with_budget(
    input: &[u8],
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let mut reservation = budget.try_reserve(0)?;
    decompress_raw_deflate_into_reservation(
        input,
        max_bytes,
        "MAX_KIWI_DECOMPRESSED_BYTES",
        budget,
        &mut reservation,
    )
}

pub fn decompress_raw_deflate(
    input: &[u8],
    max_bytes: usize,
    limit_name: &'static str,
) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    let mut reservation = budget.try_reserve(0)?;
    decompress_raw_deflate_into_reservation(input, max_bytes, limit_name, &budget, &mut reservation)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ZstdFramePreflight {
    window_bytes: usize,
    content_size: Option<u64>,
}

fn parse_zstd_frame_header(
    input: &[u8],
    max_window: usize,
    max_output: usize,
) -> DesignResult<ZstdFramePreflight> {
    if input.len() < 5 {
        return Err(DesignError::Codec("truncated Zstd frame header".to_owned()));
    }
    let magic = u32::from_le_bytes([input[0], input[1], input[2], input[3]]);
    if magic != u32::from_le_bytes(ZSTD_MAGIC) {
        return Err(DesignError::Codec(format!(
            "invalid Zstd magic: 0x{magic:08x}"
        )));
    }
    let fhd = input[4];
    let fcs_flag = fhd >> 6;
    let single_segment = ((fhd >> 5) & 1) != 0;
    let reserved = ((fhd >> 3) & 1) != 0;
    let dict_id_flag = fhd & 0x3;
    if reserved {
        return Err(DesignError::Codec(
            "invalid Zstd frame header: reserved bit set".to_owned(),
        ));
    }
    let mut pos = 5_usize;
    let mut window_bytes = 0_usize;
    if !single_segment {
        let Some(&wd) = input.get(pos) else {
            return Err(DesignError::Codec(
                "truncated Zstd window descriptor".to_owned(),
            ));
        };
        pos += 1;
        let exp = u64::from(wd >> 3);
        let mantissa = u64::from(wd & 0x7);
        let window_log = 10 + exp;
        if window_log >= 63 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_ZSTD_WINDOW_BYTES",
                actual: u64::MAX,
                max: max_window as u64,
            });
        }
        let window_base = 1_u64 << window_log;
        let window_size = window_base.saturating_add((window_base / 8).saturating_mul(mantissa));
        if window_size > max_window as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_ZSTD_WINDOW_BYTES",
                actual: window_size,
                max: max_window as u64,
            });
        }
        window_bytes = window_size as usize;
    }
    let dict_id_len = match dict_id_flag {
        0 => 0_usize,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    pos = pos
        .checked_add(dict_id_len)
        .ok_or_else(|| DesignError::Codec("Zstd frame header overflow".to_owned()))?;
    if pos > input.len() {
        return Err(DesignError::Codec(
            "truncated Zstd dictionary ID in frame header".to_owned(),
        ));
    }
    let fcs_len = match fcs_flag {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let mut content_size = None;
    if fcs_len > 0 {
        let end = pos
            .checked_add(fcs_len)
            .ok_or_else(|| DesignError::Codec("Zstd FCS length overflow".to_owned()))?;
        if end > input.len() {
            return Err(DesignError::Codec(
                "truncated Zstd frame content size".to_owned(),
            ));
        }
        let mut fcs = 0_u64;
        for (i, &b) in input[pos..end].iter().enumerate() {
            fcs |= u64::from(b) << (i * 8);
        }
        if fcs_len == 2 {
            fcs = fcs.saturating_add(256);
        }
        if fcs > max_output as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                actual: fcs,
                max: max_output as u64,
            });
        }
        if single_segment {
            if fcs > max_window as u64 {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_ZSTD_WINDOW_BYTES",
                    actual: fcs,
                    max: max_window as u64,
                });
            }
            window_bytes = fcs as usize;
        }
        content_size = Some(fcs);
    }
    Ok(ZstdFramePreflight {
        window_bytes,
        content_size,
    })
}

pub fn validate_zstd_frame_header(
    input: &[u8],
    max_window: usize,
    max_output: usize,
) -> DesignResult<()> {
    parse_zstd_frame_header(input, max_window, max_output).map(|_| ())
}

fn decompress_zstd_into_reservation(
    input: &[u8],
    max_window: usize,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    if input.is_empty() {
        return Err(DesignError::Codec("empty Zstd input".to_owned()));
    }
    let base = reservation.bytes();
    let result = (|| -> DesignResult<Vec<u8>> {
        let mut out = Vec::new();
        let mut cursor = Cursor::new(input);
        let mut chunk = [0_u8; 16 * 1024];
        while (cursor.position() as usize) < input.len() {
            let offset = cursor.position() as usize;
            let rem = &input[offset..];
            if rem.len() >= 8 {
                let magic = u32::from_le_bytes([rem[0], rem[1], rem[2], rem[3]]);
                if (ZSTD_SKIPPABLE_MIN..=ZSTD_SKIPPABLE_MAX).contains(&magic) {
                    let skip_len = u32::from_le_bytes([rem[4], rem[5], rem[6], rem[7]]) as usize;
                    let next = offset
                        .checked_add(8)
                        .and_then(|v| v.checked_add(skip_len))
                        .ok_or_else(|| {
                            DesignError::Codec("Zstd skippable frame overflow".to_owned())
                        })?;
                    if next > input.len() {
                        return Err(DesignError::Codec(
                            "truncated Zstd skippable frame".to_owned(),
                        ));
                    }
                    cursor.set_position(next as u64);
                    continue;
                }
            }
            let preflight = parse_zstd_frame_header(rem, max_window, max_bytes)?;
            if let Some(fcs) = preflight.content_size {
                let projected_out = (out.len() as u64).saturating_add(fcs);
                if projected_out > max_bytes as u64 {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                        actual: projected_out,
                        max: max_bytes as u64,
                    });
                }
            }
            // Reserve ruzstd's independent decoding window workspace before initializing the decoder.
            let window_reservation = budget.try_reserve(preflight.window_bytes)?;
            if let Some(fcs) = preflight.content_size {
                let spare_cap = out.capacity().saturating_sub(out.len()) as u64;
                let additional_needed = fcs.saturating_sub(spare_cap);
                let projected_budget =
                    (budget.current_bytes() as u64).saturating_add(additional_needed);
                if projected_budget > budget.limit_bytes() as u64 {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: projected_budget,
                        max: budget.limit_bytes() as u64,
                    });
                }
            }
            let mut decoder = StreamingDecoder::new(&mut cursor)
                .map_err(|err| DesignError::Codec(format!("Zstd decoder init failed: {err}")))?;
            loop {
                let n = decoder.read(&mut chunk).map_err(|err| {
                    DesignError::Codec(format!("Zstd decompression failed: {err}"))
                })?;
                if n == 0 {
                    break;
                }
                let next_len = out.len().saturating_add(n);
                if next_len > max_bytes {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                        actual: next_len as u64,
                        max: max_bytes as u64,
                    });
                }
                append_budgeted_chunk(&mut out, &chunk[..n], max_bytes, base, budget, reservation)?;
            }
            drop(decoder);
            drop(window_reservation);
        }
        finalize_budgeted_vec(&mut out, base, budget, reservation)?;
        Ok(out)
    })();
    if result.is_err() {
        let _ = reservation.resize(base);
    }
    result
}

pub fn decompress_zstd_with_budget(
    input: &[u8],
    max_window: usize,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let mut reservation = budget.try_reserve(0)?;
    decompress_zstd_into_reservation(input, max_window, max_bytes, budget, &mut reservation)
}

pub fn decompress_zstd(input: &[u8], max_window: usize, max_bytes: usize) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    decompress_zstd_with_budget(input, max_window, max_bytes, &budget)
}

pub fn decode_fig_container_with_budget(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(FigContainer, MemoryReservation)> {
    if bytes.len() > MAX_FIG_INPUT_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: bytes.len() as u64,
            max: MAX_FIG_INPUT_BYTES as u64,
        });
    }
    if bytes.len() < 12 {
        return Err(DesignError::Codec(
            "fig-kiwi container shorter than 12-byte header".to_owned(),
        ));
    }
    let Some(kind) = FigContainerKind::from_magic(bytes) else {
        return Err(DesignError::Codec(
            "invalid fig-kiwi container magic".to_owned(),
        ));
    };
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let mut offset = 12_usize;
    let mut chunk_count = 0_usize;
    let mut schema_range: Option<(usize, usize)> = None;
    let mut data_range: Option<(usize, usize)> = None;
    let mut extra_offset = bytes.len();
    while offset < bytes.len() {
        if offset + 4 > bytes.len() {
            return Err(DesignError::Codec(
                "truncated chunk length in fig-kiwi container".to_owned(),
            ));
        }
        let len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        offset += 4;
        let Some(end) = offset.checked_add(len) else {
            return Err(DesignError::Codec(
                "fig-kiwi chunk length overflow".to_owned(),
            ));
        };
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

    let schema_chunk = &bytes[schema_start..schema_end];
    let data_chunk = &bytes[data_start..data_end];

    let mut reservation = budget.try_reserve(0)?;
    let schema_deflated = clone_slice_budgeted(schema_chunk, budget, &mut reservation)?;

    let schema_raw = decompress_raw_deflate_into_reservation(
        schema_chunk,
        MAX_KIWI_DECOMPRESSED_BYTES,
        "MAX_KIWI_DECOMPRESSED_BYTES",
        budget,
        &mut reservation,
    )?;
    let data_raw = if is_zstd_compressed(data_chunk) {
        decompress_zstd_into_reservation(
            data_chunk,
            MAX_ZSTD_WINDOW_BYTES,
            MAX_KIWI_DECOMPRESSED_BYTES,
            budget,
            &mut reservation,
        )?
    } else {
        decompress_raw_deflate_into_reservation(
            data_chunk,
            MAX_KIWI_DECOMPRESSED_BYTES,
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
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        reserve_additional(budget, &mut reservation, header_bytes)?;
        extra_chunks.reserve_exact(extra_count);
        if extra_chunks.capacity() > extra_count {
            let extra_header_bytes = (extra_chunks.capacity() - extra_count)
                .checked_mul(std::mem::size_of::<Vec<u8>>())
                .ok_or(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: u64::MAX,
                    max: budget.limit_bytes() as u64,
                })?;
            reserve_additional(budget, &mut reservation, extra_header_bytes)?;
        }
    }
    let mut cursor = extra_offset;
    while cursor < bytes.len() {
        let len = u32::from_le_bytes([
            bytes[cursor],
            bytes[cursor + 1],
            bytes[cursor + 2],
            bytes[cursor + 3],
        ]) as usize;
        cursor += 4;
        let end = cursor + len;
        extra_chunks.push(clone_slice_budgeted(
            &bytes[cursor..end],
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
        .map_err(|_| DesignError::Codec("compressed schema chunk exceeds u32::MAX".to_owned()))?;
    let data_len = u32::try_from(data_deflated.len())
        .map_err(|_| DesignError::Codec("compressed data chunk exceeds u32::MAX".to_owned()))?;

    let total_len = 12_usize
        .checked_add(4)
        .and_then(|v| v.checked_add(schema_deflated.len()))
        .and_then(|v| v.checked_add(4))
        .and_then(|v| v.checked_add(data_deflated.len()))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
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
    let budget = RequestMemoryBudget::default();
    encode_fig_container_with_budget(kind, version, schema_raw, data_raw, &budget)
}

fn validate_zip_entry_name(name: &str) -> DesignResult<()> {
    if name.is_empty() {
        return Err(DesignError::Codec("empty ZIP entry name".to_owned()));
    }
    if name.as_bytes().contains(&0) {
        return Err(DesignError::Codec("ZIP entry name contains NUL".to_owned()));
    }
    if name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
        return Err(DesignError::Codec(format!(
            "unsafe ZIP entry path: `{name}`"
        )));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(DesignError::Codec(format!(
            "ZIP entry path contains drive prefix: `{name}`"
        )));
    }
    for seg in name.split('/') {
        if seg == ".." {
            return Err(DesignError::Codec(format!(
                "ZIP entry path traversal forbidden: `{name}`"
            )));
        }
    }
    Ok(())
}

fn read_u16_le(bytes: &[u8], offset: usize) -> DesignResult<u16> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| DesignError::Codec("ZIP offset overflow".to_owned()))?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| DesignError::Codec("unexpected EOF reading ZIP u16".to_owned()))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> DesignResult<u32> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| DesignError::Codec("ZIP offset overflow".to_owned()))?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| DesignError::Codec("unexpected EOF reading ZIP u32".to_owned()))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub fn read_zip_archive_with_budget(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(BTreeMap<String, Vec<u8>>, MemoryReservation)> {
    if bytes.len() > MAX_FIG_INPUT_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: bytes.len() as u64,
            max: MAX_FIG_INPUT_BYTES as u64,
        });
    }
    if bytes.len() < 22 {
        return Err(DesignError::Codec(
            "ZIP archive shorter than EOCD".to_owned(),
        ));
    }
    let search_start = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    for pos in (search_start..=bytes.len() - 22).rev() {
        if read_u32_le(bytes, pos)? == ZIP_EOCD_SIG {
            let comment_len = usize::from(read_u16_le(bytes, pos + 20)?);
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos
        .ok_or_else(|| DesignError::Codec("ZIP End of Central Directory not found".to_owned()))?;

    let disk_num = read_u16_le(bytes, eocd + 4)?;
    let cd_disk = read_u16_le(bytes, eocd + 6)?;
    if disk_num != 0 || cd_disk != 0 {
        return Err(DesignError::Codec(
            "multi-disk ZIP archives are unsupported".to_owned(),
        ));
    }
    let entry_count = usize::from(read_u16_le(bytes, eocd + 10)?);
    if entry_count > MAX_ZIP_ENTRIES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_ENTRIES",
            actual: entry_count as u64,
            max: MAX_ZIP_ENTRIES as u64,
        });
    }
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd + 16)? as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| DesignError::Codec("ZIP central directory range overflow".to_owned()))?;
    if cd_end > eocd {
        return Err(DesignError::Codec(
            "ZIP central directory extends past EOCD".to_owned(),
        ));
    }

    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut reservation = budget.try_reserve(0)?;
    let mut pos = cd_offset;
    let mut total_uncompressed: usize = 0;

    for _ in 0..entry_count {
        if pos + 46 > cd_end {
            return Err(DesignError::Codec(
                "truncated ZIP central directory header".to_owned(),
            ));
        }
        if read_u32_le(bytes, pos)? != ZIP_CENTRAL_DIR_SIG {
            return Err(DesignError::Codec(
                "invalid ZIP central directory signature".to_owned(),
            ));
        }
        let flags = read_u16_le(bytes, pos + 8)?;
        if (flags & ZIP_FLAG_ENCRYPTED) != 0 {
            return Err(DesignError::Codec(
                "encrypted ZIP entries are unsupported".to_owned(),
            ));
        }
        let method = read_u16_le(bytes, pos + 10)?;
        let expected_crc = read_u32_le(bytes, pos + 16)?;
        let comp_size = read_u32_le(bytes, pos + 20)? as usize;
        let uncomp_size = read_u32_le(bytes, pos + 24)? as usize;
        let name_len = usize::from(read_u16_le(bytes, pos + 28)?);
        let extra_len = usize::from(read_u16_le(bytes, pos + 30)?);
        let comment_len = usize::from(read_u16_le(bytes, pos + 32)?);
        let local_offset = read_u32_le(bytes, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| DesignError::Codec("ZIP entry name length overflow".to_owned()))?;
        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| {
                DesignError::Codec("ZIP central directory stride overflow".to_owned())
            })?;
        if next_pos > cd_end {
            return Err(DesignError::Codec(
                "ZIP central directory entry extends past central directory".to_owned(),
            ));
        }
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|err| DesignError::Codec(format!("non-UTF-8 ZIP entry name: {err}")))?;
        pos = next_pos;

        validate_zip_entry_name(name)?;
        if name.ends_with('/') {
            continue;
        }

        let projected_total = total_uncompressed.saturating_add(uncomp_size);
        if projected_total > MAX_ZIP_UNCOMPRESSED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
                actual: projected_total as u64,
                max: MAX_ZIP_UNCOMPRESSED_BYTES as u64,
            });
        }

        // Local header may omit size/CRC when bit 3 (data descriptor) is set; rely on central directory sizes.
        if local_offset
            .checked_add(30)
            .is_none_or(|end| end > cd_offset)
        {
            return Err(DesignError::Codec(format!(
                "ZIP local header out of bounds for `{name}`"
            )));
        }
        if read_u32_le(bytes, local_offset)? != ZIP_LOCAL_HEADER_SIG {
            return Err(DesignError::Codec(format!(
                "invalid ZIP local header signature for `{name}`"
            )));
        }
        let local_name_len = usize::from(read_u16_le(bytes, local_offset + 26)?);
        let local_extra_len = usize::from(read_u16_le(bytes, local_offset + 28)?);
        let data_start = local_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(local_name_len))
            .and_then(|v| v.checked_add(local_extra_len))
            .ok_or_else(|| DesignError::Codec("ZIP local data offset overflow".to_owned()))?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| DesignError::Codec("ZIP compressed data range overflow".to_owned()))?;
        if data_end > cd_offset {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{name}` payload extends past central directory"
            )));
        }
        let compressed = &bytes[data_start..data_end];
        let remaining_budget = MAX_ZIP_UNCOMPRESSED_BYTES.saturating_sub(total_uncompressed);
        reserve_additional(budget, &mut reservation, name.len())?;
        let mut name_owned = String::new();
        name_owned.reserve_exact(name.len());
        name_owned.push_str(name);
        if name_owned.capacity() > name.len() {
            reserve_additional(budget, &mut reservation, name_owned.capacity() - name.len())?;
        }
        let payload = match method {
            ZIP_METHOD_STORE => {
                if comp_size != uncomp_size {
                    return Err(DesignError::Codec(format!(
                        "ZIP stored entry `{name_owned}` size mismatch: comp {comp_size} != uncomp {uncomp_size}"
                    )));
                }
                if compressed.len() > remaining_budget {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
                        actual: (total_uncompressed + compressed.len()) as u64,
                        max: MAX_ZIP_UNCOMPRESSED_BYTES as u64,
                    });
                }
                clone_slice_budgeted(compressed, budget, &mut reservation)?
            }
            ZIP_METHOD_DEFLATE => decompress_raw_deflate_into_reservation(
                compressed,
                remaining_budget,
                "MAX_ZIP_UNCOMPRESSED_BYTES",
                budget,
                &mut reservation,
            )?,
            other => {
                return Err(DesignError::Codec(format!(
                    "unsupported ZIP compression method {other} for `{name_owned}`"
                )));
            }
        };
        if payload.len() != uncomp_size {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{name_owned}` decompressed length {} != declared {uncomp_size}",
                payload.len()
            )));
        }
        let actual_crc = crc32fast::hash(&payload);
        if actual_crc != expected_crc {
            return Err(DesignError::Codec(format!(
                "ZIP entry `{name_owned}` CRC-32 mismatch: expected 0x{expected_crc:08x}, got 0x{actual_crc:08x}"
            )));
        }
        total_uncompressed = total_uncompressed.saturating_add(payload.len());
        let name_cap = name_owned.capacity();
        if let Some(prev) = entries.insert(name_owned, payload) {
            let released = prev.capacity().saturating_add(name_cap);
            drop(prev);
            let _ = reservation.resize(reservation.bytes().saturating_sub(released));
        }
    }

    Ok((entries, reservation))
}

pub fn read_zip_archive(bytes: &[u8]) -> DesignResult<BTreeMap<String, Vec<u8>>> {
    let budget = RequestMemoryBudget::default();
    let (entries, _reservation) = read_zip_archive_with_budget(bytes, &budget)?;
    Ok(entries)
}

#[derive(Debug, Clone)]
pub struct ZipWriteEntry {
    pub data: Vec<u8>,
    pub deflate: bool,
}

pub fn write_zip_archive_with_budget(
    entries: &BTreeMap<String, ZipWriteEntry>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    write_zip_archive_with_budget_and_limit(entries, budget, None)
}

pub fn write_zip_archive_with_budget_and_limit(
    entries: &BTreeMap<String, ZipWriteEntry>,
    budget: &RequestMemoryBudget,
    max_archive_bytes: Option<usize>,
) -> DesignResult<Vec<u8>> {
    if entries.len() > MAX_ZIP_ENTRIES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_ENTRIES",
            actual: entries.len() as u64,
            max: MAX_ZIP_ENTRIES as u64,
        });
    }
    let entry_count = u16::try_from(entries.len())
        .map_err(|_| DesignError::Codec("ZIP entry count exceeds u16::MAX".to_owned()))?;
    let archive_overflow_err = || {
        if let Some(max_bytes) = max_archive_bytes {
            DesignError::LimitExceeded {
                limit: "MAX_FIG_INPUT_BYTES",
                actual: u64::MAX,
                max: max_bytes as u64,
            }
        } else {
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            }
        }
    };

    struct PreparedEntry<'a> {
        name: &'a [u8],
        flags: u16,
        method: u16,
        crc: u32,
        comp_size: u32,
        uncomp_size: u32,
        local_offset: u32,
        payload: Cow<'a, [u8]>,
    }

    let mut reservation = budget.try_reserve(0)?;
    let mut prepared = Vec::new();
    if !entries.is_empty() {
        let meta_bytes = entries
            .len()
            .checked_mul(std::mem::size_of::<PreparedEntry<'_>>())
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        reserve_additional(budget, &mut reservation, meta_bytes)?;
        prepared.reserve_exact(entries.len());
        if prepared.capacity() > entries.len() {
            let extra_meta_bytes = (prepared.capacity() - entries.len())
                .checked_mul(std::mem::size_of::<PreparedEntry<'_>>())
                .ok_or(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: u64::MAX,
                    max: budget.limit_bytes() as u64,
                })?;
            reserve_additional(budget, &mut reservation, extra_meta_bytes)?;
        }
    }

    let mut local_total: usize = 0;
    let mut cd_total: usize = 0;

    for (name, entry) in entries {
        validate_zip_entry_name(name)?;
        let name_bytes = name.as_bytes();
        let _ = u16::try_from(name_bytes.len())
            .map_err(|_| DesignError::Codec("ZIP entry name exceeds u16::MAX".to_owned()))?;
        let flags = if name.is_ascii() { 0 } else { ZIP_FLAG_UTF8 };
        let crc = crc32fast::hash(&entry.data);
        let (method, payload) = if entry.deflate {
            (
                ZIP_METHOD_DEFLATE,
                Cow::Owned(compress_raw_deflate_into_reservation(
                    &entry.data,
                    budget,
                    &mut reservation,
                )?),
            )
        } else {
            (ZIP_METHOD_STORE, Cow::Borrowed(entry.data.as_slice()))
        };
        let comp_size = u32::try_from(payload.len())
            .map_err(|_| DesignError::Codec("ZIP compressed entry exceeds u32::MAX".to_owned()))?;
        let uncomp_size = u32::try_from(entry.data.len()).map_err(|_| {
            DesignError::Codec("ZIP uncompressed entry exceeds u32::MAX".to_owned())
        })?;
        let local_offset = u32::try_from(local_total)
            .map_err(|_| DesignError::Codec("ZIP archive offset exceeds u32::MAX".to_owned()))?;

        local_total = local_total
            .checked_add(30)
            .and_then(|v| v.checked_add(name_bytes.len()))
            .and_then(|v| v.checked_add(payload.len()))
            .ok_or_else(archive_overflow_err)?;
        cd_total = cd_total
            .checked_add(46)
            .and_then(|v| v.checked_add(name_bytes.len()))
            .ok_or_else(archive_overflow_err)?;
        if let Some(max_bytes) = max_archive_bytes {
            let running_total = local_total
                .checked_add(cd_total)
                .and_then(|v| v.checked_add(ZIP_EOCD_BYTES))
                .ok_or_else(archive_overflow_err)?;
            if running_total > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_FIG_INPUT_BYTES",
                    actual: running_total as u64,
                    max: max_bytes as u64,
                });
            }
        }

        prepared.push(PreparedEntry {
            name: name_bytes,
            flags,
            method,
            crc,
            comp_size,
            uncomp_size,
            local_offset,
            payload,
        });
    }

    let cd_offset = u32::try_from(local_total).map_err(|_| {
        DesignError::Codec("ZIP central directory offset exceeds u32::MAX".to_owned())
    })?;
    let cd_size = u32::try_from(cd_total).map_err(|_| {
        DesignError::Codec("ZIP central directory size exceeds u32::MAX".to_owned())
    })?;
    let total_archive_bytes = local_total
        .checked_add(cd_total)
        .and_then(|v| v.checked_add(ZIP_EOCD_BYTES))
        .ok_or_else(archive_overflow_err)?;
    if let Some(max_bytes) = max_archive_bytes
        && total_archive_bytes > max_bytes
    {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: total_archive_bytes as u64,
            max: max_bytes as u64,
        });
    }

    reserve_additional(budget, &mut reservation, total_archive_bytes)?;
    let mut out = Vec::new();
    out.reserve_exact(total_archive_bytes);
    if out.capacity() > total_archive_bytes {
        reserve_additional(
            budget,
            &mut reservation,
            out.capacity() - total_archive_bytes,
        )?;
    }

    for entry in &prepared {
        let name_len = entry.name.len() as u16;
        out.extend_from_slice(&ZIP_LOCAL_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&entry.flags.to_le_bytes());
        out.extend_from_slice(&entry.method.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_TIME.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_DATE.to_le_bytes());
        out.extend_from_slice(&entry.crc.to_le_bytes());
        out.extend_from_slice(&entry.comp_size.to_le_bytes());
        out.extend_from_slice(&entry.uncomp_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(entry.name);
        out.extend_from_slice(&entry.payload);
    }

    for entry in &prepared {
        let name_len = entry.name.len() as u16;
        out.extend_from_slice(&ZIP_CENTRAL_DIR_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&entry.flags.to_le_bytes());
        out.extend_from_slice(&entry.method.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_TIME.to_le_bytes());
        out.extend_from_slice(&FIXED_DOS_DATE.to_le_bytes());
        out.extend_from_slice(&entry.crc.to_le_bytes());
        out.extend_from_slice(&entry.comp_size.to_le_bytes());
        out.extend_from_slice(&entry.uncomp_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&entry.local_offset.to_le_bytes());
        out.extend_from_slice(entry.name);
    }

    out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());

    debug_assert_eq!(out.len(), total_archive_bytes);
    Ok(out)
}

pub fn write_zip_archive(entries: &BTreeMap<String, ZipWriteEntry>) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    write_zip_archive_with_budget(entries, &budget)
}
