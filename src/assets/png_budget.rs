use std::io::Cursor;

use image::{
    ColorType, DynamicImage, ImageDecoder as _, ImageError, ImageFormat, ImageReader, Limits,
};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::RgbaImage;
use crate::limits::{
    DesignLimits, ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE,
    MAX_IMAGE_ENCODED_BYTES, MAX_PEAK_REQUEST_BYTES, MemoryReservation, RequestMemoryBudget,
    ReservationHandle, estimate_image_decode_scratch_bytes,
};

pub use super::reduce::{
    IMAGE_DECODE_REDUCED_CODE, ImageReduction, StreamedPng, decode_png_stream, verify_png_stream,
};

pub(crate) use super::reduce::stream_png_rows;

pub(super) const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const PNG_IHDR_CHUNK_LEN: u32 = 13;
const PNG_MIN_HEADER_LEN: usize = 33;

pub(super) fn limit_err(limit: &'static str, actual: u64, max: u64) -> DesignError {
    DesignError::LimitExceeded { limit, actual, max }
}

pub(super) fn val_err(msg: impl Into<String>) -> DesignError {
    DesignError::Validation(msg.into())
}

fn read_be_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

pub fn enforce_budget_ceiling(budget: &RequestMemoryBudget) -> DesignResult<()> {
    let limit = budget.limit_bytes();
    if limit > MAX_PEAK_REQUEST_BYTES {
        return Err(limit_err(
            "MAX_PEAK_REQUEST_BYTES",
            limit as u64,
            MAX_PEAK_REQUEST_BYTES as u64,
        ));
    }
    Ok(())
}

pub fn read_bytes_budgeted(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    enforce_budget_ceiling(budget)?;
    let digest = fs.stat_digest(rel_path)?;
    if digest.len > max_bytes as u64 {
        return Err(limit_err("read_bytes", digest.len, max_bytes as u64));
    }
    let expected_len = usize::try_from(digest.len)
        .map_err(|_| limit_err("read_bytes", digest.len, max_bytes as u64))?;
    let mut res = budget.try_reserve(expected_len)?;
    let bytes = match fs.read_bytes_fixed_cap(rel_path, expected_len) {
        Ok(bytes) => bytes,
        Err(DesignError::LimitExceeded {
            limit: "read_bytes_fixed_cap" | "read_bytes",
            ..
        }) if expected_len < max_bytes => {
            return Err(DesignError::Merge(format!(
                "file `{rel_path}` grew concurrently beyond reserved size {expected_len}"
            )));
        }
        Err(err) => return Err(err),
    };
    let resident = bytes.capacity().max(bytes.len());
    if resident != res.bytes() {
        res.resize(resident)?;
    }
    Ok((bytes, res))
}

fn parse_ihdr(
    png_bytes: &[u8],
    max_edge: u32,
    max_decoded_bytes: usize,
) -> DesignResult<(u32, u32, u8, u8)> {
    if png_bytes.is_empty() {
        return Err(val_err("PNG data is empty"));
    }
    if png_bytes.len() > MAX_IMAGE_ENCODED_BYTES {
        return Err(limit_err(
            "MAX_IMAGE_ENCODED_BYTES",
            png_bytes.len() as u64,
            MAX_IMAGE_ENCODED_BYTES as u64,
        ));
    }
    if png_bytes.len() < PNG_MIN_HEADER_LEN {
        return Err(val_err(format!(
            "PNG data too short ({} bytes < {PNG_MIN_HEADER_LEN})",
            png_bytes.len()
        )));
    }
    if &png_bytes[..8] != PNG_SIGNATURE {
        return Err(val_err("invalid PNG signature"));
    }
    let ihdr_len = read_be_u32(png_bytes, 8);
    if ihdr_len != PNG_IHDR_CHUNK_LEN {
        return Err(val_err(format!(
            "invalid PNG IHDR length {ihdr_len} (expected {PNG_IHDR_CHUNK_LEN})"
        )));
    }
    if &png_bytes[12..16] != b"IHDR" {
        return Err(val_err("invalid PNG: first chunk is not IHDR"));
    }
    let (width, height) = (read_be_u32(png_bytes, 16), read_be_u32(png_bytes, 20));
    if width == 0 || height == 0 {
        return Err(val_err(format!(
            "invalid PNG dimensions {width}x{height}: must be non-zero"
        )));
    }
    let eff_max_edge = max_edge.min(MAX_IMAGE_EDGE);
    if width > eff_max_edge || height > eff_max_edge {
        return Err(limit_err(
            "MAX_IMAGE_EDGE",
            u64::from(width.max(height)),
            u64::from(eff_max_edge),
        ));
    }
    let eff_max_decoded = max_decoded_bytes.min(MAX_IMAGE_DECODED_BYTES);
    let rgba_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|p| p.checked_mul(4));
    if rgba_bytes.is_none_or(|b| b > eff_max_decoded as u64) {
        return Err(limit_err(
            "MAX_IMAGE_DECODED_BYTES",
            rgba_bytes.unwrap_or(u64::MAX),
            eff_max_decoded as u64,
        ));
    }
    Ok((width, height, png_bytes[24], png_bytes[25]))
}

pub fn validate_png_stream(
    png_bytes: &[u8],
    max_edge: u32,
    max_decoded_bytes: usize,
) -> DesignResult<(u32, u32, u8, u8)> {
    let header = parse_ihdr(png_bytes, max_edge, max_decoded_bytes)?;
    let (mut offset, mut chunk_idx, mut saw_idat) = (PNG_SIGNATURE.len(), 0usize, false);

    while offset < png_bytes.len() {
        let (len_end, data_off) = (
            offset
                .checked_add(4)
                .ok_or_else(|| val_err("PNG chunk offset overflow"))?,
            offset
                .checked_add(8)
                .ok_or_else(|| val_err("PNG chunk offset overflow"))?,
        );
        if data_off > png_bytes.len() {
            return Err(val_err(format!(
                "truncated PNG chunk header at offset {offset}"
            )));
        }
        let chunk_len = read_be_u32(png_bytes, offset);
        let chunk_len_usize =
            usize::try_from(chunk_len).map_err(|_| val_err("PNG chunk length overflows usize"))?;
        let crc_off = data_off
            .checked_add(chunk_len_usize)
            .ok_or_else(|| val_err("PNG chunk length overflow"))?;
        let next_off = crc_off
            .checked_add(4)
            .ok_or_else(|| val_err("PNG chunk CRC offset overflow"))?;
        if next_off > png_bytes.len() {
            return Err(val_err(format!(
                "truncated PNG chunk at offset {offset}: expected end {next_off}, len {}",
                png_bytes.len()
            )));
        }
        let chunk_type = &png_bytes[len_end..data_off];
        let stored_crc = read_be_u32(png_bytes, crc_off);
        let computed_crc = crc32fast::hash(&png_bytes[len_end..crc_off]);
        if computed_crc != stored_crc {
            return Err(val_err(format!(
                "PNG CRC mismatch at offset {offset}: computed {computed_crc:#010x} != stored {stored_crc:#010x}"
            )));
        }
        if chunk_idx == 0 && chunk_type != b"IHDR" {
            return Err(val_err("invalid PNG: first chunk is not IHDR"));
        }
        if chunk_idx > 0 && chunk_type == b"IHDR" {
            return Err(val_err("invalid PNG: duplicate IHDR chunk"));
        }
        if chunk_type == b"IDAT" {
            saw_idat = true;
        } else if chunk_type == b"IEND" {
            if chunk_len != 0 {
                return Err(val_err(format!(
                    "invalid PNG: IEND chunk must be empty (got {chunk_len} bytes)"
                )));
            }
            if next_off != png_bytes.len() {
                return Err(val_err(format!(
                    "invalid PNG: trailing data after IEND ({} extra bytes)",
                    png_bytes.len() - next_off
                )));
            }
            if !saw_idat {
                return Err(val_err("invalid PNG: missing IDAT chunk"));
            }
            return Ok(header);
        }
        offset = next_off;
        chunk_idx += 1;
    }

    Err(val_err("invalid PNG: missing IEND chunk"))
}

fn conservative_ihdr_native_bytes(
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    rgba_bytes: usize,
) -> Option<usize> {
    let channels = match color_type {
        0 => 1usize,
        2 => 3usize,
        // `image` expands palette PNGs (color_type 3) to RGB/RGBA.
        3 => 4usize,
        4 => 2usize,
        6 => 4usize,
        _ => return rgba_bytes.checked_mul(2),
    };
    let bytes_per_sample = if bit_depth == 16 { 2usize } else { 1usize };
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(channels)?
        .checked_mul(bytes_per_sample)
}

fn map_image_err(err: ImageError, budget: &RequestMemoryBudget) -> DesignError {
    match err {
        ImageError::Limits(_) => limit_err(
            "MAX_PEAK_REQUEST_BYTES",
            u64::MAX,
            budget.limit_bytes() as u64,
        ),
        other => DesignError::Validation(format!("PNG decode failed: {other}")),
    }
}

/// Builds image limits binding `max_alloc` strictly to `scratch_bytes` so decoder scratch and output buffers stay separate.
pub fn png_decoder_limits(max_edge: u32, scratch_bytes: usize) -> Limits {
    let eff_max_edge = max_edge.min(MAX_IMAGE_EDGE);
    let mut img_limits = Limits::default();
    img_limits.max_image_width = Some(eff_max_edge);
    img_limits.max_image_height = Some(eff_max_edge);
    img_limits.max_alloc = Some(u64::try_from(scratch_bytes).unwrap_or(u64::MAX));
    img_limits
}

pub fn decode_png_rgba_budgeted_precharged(
    png_bytes: &[u8],
    limits: &DesignLimits,
    encoded_precharged: bool,
    budget: &RequestMemoryBudget,
) -> DesignResult<RgbaImage> {
    enforce_budget_ceiling(budget)?;
    let (width, height, bit_depth, color_type) = validate_png_stream(
        png_bytes,
        limits.max_image_edge,
        limits.max_image_decoded_bytes,
    )?;
    let _encoded_res = (!encoded_precharged)
        .then(|| budget.try_reserve(png_bytes.len()))
        .transpose()?;

    let eff_max_edge = limits.max_image_edge.min(MAX_IMAGE_EDGE);
    let eff_max_decoded = limits.max_image_decoded_bytes.min(MAX_IMAGE_DECODED_BYTES);
    let peak_err = || {
        limit_err(
            "MAX_PEAK_REQUEST_BYTES",
            u64::MAX,
            budget.limit_bytes() as u64,
        )
    };
    let dec_err =
        |actual: u64| limit_err("MAX_IMAGE_DECODED_BYTES", actual, eff_max_decoded as u64);

    let rgba_bytes =
        usize::try_from(u64::from(width) * u64::from(height) * 4).map_err(|_| dec_err(u64::MAX))?;
    let scratch_bytes =
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Png, width, height, png_bytes.len())
            .ok_or_else(peak_err)?;
    let ihdr_native =
        conservative_ihdr_native_bytes(width, height, bit_depth, color_type, rgba_bytes)
            .ok_or_else(|| dec_err(u64::MAX))?;
    if ihdr_native > eff_max_decoded {
        return Err(dec_err(ihdr_native as u64));
    }
    let scratch_res = budget.try_reserve(scratch_bytes)?;
    let conv_extra = if color_type == 6 && bit_depth == 8 {
        0
    } else {
        rgba_bytes
    };
    let mut output_res =
        budget.try_reserve(ihdr_native.checked_add(conv_extra).ok_or_else(peak_err)?)?;

    let img_limits = png_decoder_limits(eff_max_edge, scratch_bytes);
    let mut reader = ImageReader::with_format(Cursor::new(png_bytes), ImageFormat::Png);
    reader.limits(img_limits);
    let decoder = reader
        .into_decoder()
        .map_err(|e| map_image_err(e, budget))?;
    let (dw, dh) = decoder.dimensions();
    if (dw, dh) != (width, height) {
        return Err(val_err(format!(
            "PNG decoder dimensions {dw}x{dh} do not match IHDR {width}x{height}"
        )));
    }
    let native_bytes = usize::try_from(decoder.total_bytes()).unwrap_or(usize::MAX);
    if native_bytes > eff_max_decoded {
        return Err(dec_err(native_bytes as u64));
    }
    let actual_conv = if decoder.color_type() == ColorType::Rgba8 {
        0
    } else {
        rgba_bytes
    };
    let output_needed = native_bytes.checked_add(actual_conv).ok_or_else(peak_err)?;
    if output_needed > output_res.bytes() {
        output_res.resize(output_needed)?;
    }

    let decoded = DynamicImage::from_decoder(decoder).map_err(|e| map_image_err(e, budget))?;
    drop(scratch_res);
    if (decoded.width(), decoded.height()) != (width, height) {
        return Err(val_err(format!(
            "decoded PNG dimensions {}x{} do not match IHDR {width}x{height}",
            decoded.width(),
            decoded.height()
        )));
    }
    let pixels = decoded.into_rgba8().into_raw();
    if pixels.len() != rgba_bytes {
        return Err(val_err(format!(
            "decoded RGBA buffer length {} != expected {rgba_bytes}",
            pixels.len()
        )));
    }
    output_res.resize(pixels.capacity().max(rgba_bytes))?;
    Ok(RgbaImage {
        width,
        height,
        pixels,
        budget_guard: ReservationHandle::from_reservation(output_res),
    })
}

pub fn decode_png_rgba_budgeted(
    png_bytes: &[u8],
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<RgbaImage> {
    decode_png_rgba_budgeted_precharged(png_bytes, limits, false, budget)
}

pub fn read_and_decode_png_budgeted(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<RgbaImage> {
    let (bytes, enc_res) = read_bytes_budgeted(fs, rel_path, MAX_IMAGE_ENCODED_BYTES, budget)?;
    let image = decode_png_rgba_budgeted_precharged(&bytes, limits, true, budget)?;
    drop((bytes, enc_res));
    Ok(image)
}
