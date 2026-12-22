use std::io::Cursor;

use image::{ImageError, ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};

use crate::assets::png_budget::PNG_SIGNATURE;
use crate::assets::reduce::{ensure_sha256_format, ensure_sha256_matches, verify_png_stream};
use crate::error::{DesignError, DesignResult};
use crate::ir::{AssetSnapshot, AssetStream};
use crate::limits::{
    DesignLimits, ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE,
    MAX_IMAGE_ENCODED_BYTES, RequestMemoryBudget, estimate_image_decode_total_bytes,
};

pub fn verify_image_bytes(
    bytes: &[u8],
    expected_sha256: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<AssetSnapshot> {
    let limits = limits.clamped_to_hard_ceilings();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    verify_image_bytes_with_budget(bytes, expected_sha256, &limits, &budget)
}

pub fn verify_image_bytes_with_budget(
    bytes: &[u8],
    expected_sha256: Option<&str>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<AssetSnapshot> {
    let limits = limits.clamped_to_hard_ceilings();
    if bytes.is_empty() {
        return Err(DesignError::Validation("image asset is empty".to_owned()));
    }
    let stream_png = needs_png_stream(bytes, &limits);
    if bytes.len() > MAX_IMAGE_ENCODED_BYTES && !stream_png {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            actual: bytes.len() as u64,
            max: MAX_IMAGE_ENCODED_BYTES as u64,
        });
    }
    if bytes.len() > limits.max_project_total_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "max_project_total_bytes",
            actual: bytes.len() as u64,
            max: limits.max_project_total_bytes as u64,
        });
    }

    if stream_png {
        let stream = AssetStream::from_slice(bytes);
        return verify_png_stream(stream, expected_sha256, &limits, budget);
    }

    let sha256 = sha256_hex(bytes);
    ensure_sha256_format(expected_sha256)?;
    ensure_sha256_matches(expected_sha256, &sha256)?;

    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| DesignError::Validation(format!("failed to sniff image format: {err}")))?;
    let format = reader.format().ok_or_else(|| {
        DesignError::UnsupportedFeature("unrecognized image asset format".to_owned())
    })?;
    let ext = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::WebP => "webp",
        other => {
            return Err(DesignError::UnsupportedFeature(format!(
                "unsupported image format `{other:?}`; only PNG, JPEG, and WebP are allowed"
            )));
        }
    };

    let header = probe_image_header(bytes, format)?;
    let width = header.width;
    let height = header.height;
    if width == 0 || height == 0 {
        return Err(DesignError::Validation(format!(
            "image dimensions must be non-zero, got {width}x{height}"
        )));
    }
    let max_image_edge = limits.max_image_edge.min(MAX_IMAGE_EDGE);
    let max_dim = width.max(height);
    if max_dim > max_image_edge {
        return Err(DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: u64::from(max_dim),
            max: u64::from(max_image_edge),
        });
    }

    let max_decoded_bytes = limits.max_image_decoded_bytes.min(MAX_IMAGE_DECODED_BYTES);
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(header.decoded_bytes_per_pixel))
        .ok_or(DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual: u64::MAX,
            max: max_decoded_bytes as u64,
        })?;
    if decoded_bytes > max_decoded_bytes as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual: decoded_bytes,
            max: max_decoded_bytes as u64,
        });
    }

    let base_total =
        estimate_image_decode_total_bytes(header.decode_format, width, height, bytes.len()).ok_or(
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            },
        )?;
    let rgba_output = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    let extra_output = decoded_bytes.saturating_sub(rgba_output);
    let transient_bytes =
        (base_total as u64)
            .checked_add(extra_output)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    let transient_bytes_usize =
        usize::try_from(transient_bytes).map_err(|_| DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: transient_bytes,
            max: budget.limit_bytes() as u64,
        })?;
    let _decode_reservation = budget.try_reserve(transient_bytes_usize)?;

    let mut img_limits = Limits::no_limits();
    img_limits.max_image_width = Some(max_image_edge);
    img_limits.max_image_height = Some(max_image_edge);
    img_limits.max_alloc = Some(max_decoded_bytes as u64);
    let mut decode_reader = ImageReader::with_format(Cursor::new(bytes), format);
    decode_reader.limits(img_limits);
    if let Err(err) = decode_reader.decode() {
        return Err(match err {
            ImageError::Limits(_) => DesignError::LimitExceeded {
                limit: "max_image_decoded_bytes",
                actual: decoded_bytes,
                max: max_decoded_bytes as u64,
            },
            other => DesignError::Validation(format!("corrupt or truncated {ext} image: {other}")),
        });
    }

    Ok(AssetSnapshot {
        sha256,
        ext: ext.to_owned(),
        width: Some(width),
        height: Some(height),
        byte_len: bytes.len(),
    })
}

struct ImageHeaderInfo {
    width: u32,
    height: u32,
    decode_format: ImageDecodeFormat,
    decoded_bytes_per_pixel: u64,
    interlaced: bool,
}

/// True for a non-interlaced PNG over the encoded or decoded cap; bad headers keep the strict path.
fn needs_png_stream(bytes: &[u8], limits: &DesignLimits) -> bool {
    if !bytes.starts_with(PNG_SIGNATURE) {
        return false;
    }
    probe_png_header(bytes).is_ok_and(|header| {
        let decoded_bytes = u64::from(header.width)
            .saturating_mul(u64::from(header.height))
            .saturating_mul(header.decoded_bytes_per_pixel);
        let max_decoded_bytes = limits.max_image_decoded_bytes.min(MAX_IMAGE_DECODED_BYTES);
        !header.interlaced
            && (bytes.len() > MAX_IMAGE_ENCODED_BYTES || decoded_bytes > max_decoded_bytes as u64)
    })
}

fn probe_image_header(bytes: &[u8], format: ImageFormat) -> DesignResult<ImageHeaderInfo> {
    match format {
        ImageFormat::Png => probe_png_header(bytes),
        ImageFormat::Jpeg => probe_jpeg_header(bytes),
        ImageFormat::WebP => probe_webp_header(bytes),
        other => Err(DesignError::UnsupportedFeature(format!(
            "unsupported image format `{other:?}`; only PNG, JPEG, and WebP are allowed"
        ))),
    }
}

fn png_has_trns_chunk(bytes: &[u8]) -> bool {
    let mut i = 8usize;
    while i <= bytes.len().saturating_sub(8) {
        let chunk_len =
            u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        let chunk_type = &bytes[i + 4..i + 8];
        if chunk_type == b"tRNS" {
            return true;
        }
        if chunk_type == b"IDAT" || chunk_type == b"IEND" {
            return false;
        }
        let Some(next) = i
            .checked_add(8)
            .and_then(|end| end.checked_add(chunk_len))
            .and_then(|end| end.checked_add(4))
        else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        i = next;
    }
    false
}

fn probe_png_header(bytes: &[u8]) -> DesignResult<ImageHeaderInfo> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    let info = decoder
        .read_header_info()
        .map_err(|err| DesignError::Validation(format!("invalid PNG header: {err}")))?;
    let decoded_bytes_per_pixel = match info.bit_depth {
        png::BitDepth::Sixteen => {
            let channels: u64 = match info.color_type {
                png::ColorType::Grayscale => 1,
                png::ColorType::GrayscaleAlpha => 2,
                png::ColorType::Rgb if png_has_trns_chunk(bytes) => 4,
                png::ColorType::Rgb => 3,
                png::ColorType::Rgba | png::ColorType::Indexed => 4,
            };
            (channels * 2).max(4)
        }
        png::BitDepth::One | png::BitDepth::Two | png::BitDepth::Four | png::BitDepth::Eight => 4,
    };
    Ok(ImageHeaderInfo {
        width: info.width,
        height: info.height,
        decode_format: ImageDecodeFormat::Png,
        decoded_bytes_per_pixel,
        interlaced: info.interlaced,
    })
}

fn probe_jpeg_header(bytes: &[u8]) -> DesignResult<ImageHeaderInfo> {
    if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(DesignError::Validation(
            "invalid JPEG header: missing SOI marker".to_owned(),
        ));
    }
    let mut i = 2usize;
    while i < bytes.len() {
        if bytes[i] != 0xFF {
            return Err(DesignError::Validation(
                "invalid JPEG header: expected marker prefix".to_owned(),
            ));
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;

        match marker {
            0x00 => {
                return Err(DesignError::Validation(
                    "invalid JPEG header: unexpected stuffed byte before SOF".to_owned(),
                ));
            }
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => break,
            _ => {}
        }

        if i + 2 > bytes.len() {
            return Err(DesignError::Validation(
                "invalid JPEG header: truncated segment length".to_owned(),
            ));
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        let Some(seg_end) = i.checked_add(seg_len) else {
            return Err(DesignError::Validation(
                "invalid JPEG header: segment length overflow".to_owned(),
            ));
        };
        if seg_len < 2 || seg_end > bytes.len() {
            return Err(DesignError::Validation(
                "invalid JPEG header: truncated segment payload".to_owned(),
            ));
        }
        let seg = &bytes[i..seg_end];
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if seg.len() < 7 {
                return Err(DesignError::Validation(
                    "invalid JPEG header: truncated SOF segment".to_owned(),
                ));
            }
            let height = u32::from(u16::from_be_bytes([seg[3], seg[4]]));
            let width = u32::from(u16::from_be_bytes([seg[5], seg[6]]));
            let progressive = matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE);
            return Ok(ImageHeaderInfo {
                width,
                height,
                decode_format: ImageDecodeFormat::Jpeg { progressive },
                decoded_bytes_per_pixel: 4,
                interlaced: false,
            });
        }
        i = seg_end;
    }
    Err(DesignError::Validation(
        "invalid JPEG header: missing SOF marker".to_owned(),
    ))
}

fn webp_vp8x_has_alpha_chunk(bytes: &[u8], first_chunk_size: usize) -> bool {
    let Some(padded_first) = first_chunk_size.checked_add(first_chunk_size & 1) else {
        return false;
    };
    let Some(mut pos) = 20usize.checked_add(padded_first) else {
        return false;
    };
    while pos <= bytes.len().saturating_sub(8) {
        let fourcc = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let Some(payload_start) = pos.checked_add(8) else {
            return false;
        };
        let Some(padded_size) = chunk_size.checked_add(chunk_size & 1) else {
            return false;
        };
        let Some(next) = payload_start.checked_add(padded_size) else {
            return false;
        };
        if fourcc == b"ALPH" {
            return true;
        }
        if fourcc == b"VP8L" {
            let available = bytes.len().saturating_sub(payload_start);
            let vp8l_payload = &bytes[payload_start..payload_start + chunk_size.min(available)];
            if vp8l_payload.len() >= 5 && vp8l_payload[0] == 0x2f {
                let header = u32::from_le_bytes([
                    vp8l_payload[1],
                    vp8l_payload[2],
                    vp8l_payload[3],
                    vp8l_payload[4],
                ]);
                if (header >> 29) == 0 && ((header >> 28) & 1) != 0 {
                    return true;
                }
            }
        }
        pos = next;
    }
    false
}

fn probe_webp_header(bytes: &[u8]) -> DesignResult<ImageHeaderInfo> {
    if bytes.len() < 20 {
        return Err(DesignError::Validation(
            "invalid WebP header: truncated RIFF header".to_owned(),
        ));
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(DesignError::Validation(
            "invalid WebP header: missing RIFF/WEBP signature".to_owned(),
        ));
    }
    let chunk_fourcc = &bytes[12..16];
    let chunk_size = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    let available = bytes.len() - 20;
    let payload = &bytes[20..20 + chunk_size.min(available)];

    let (width, height, decode_format) = match chunk_fourcc {
        b"VP8 " => {
            if payload.len() < 10 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8 header: truncated frame header".to_owned(),
                ));
            }
            if payload[0] & 1 != 0 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8 header: expected keyframe".to_owned(),
                ));
            }
            if payload[3..6] != [0x9d, 0x01, 0x2a] {
                return Err(DesignError::Validation(
                    "invalid WebP VP8 header: invalid start code".to_owned(),
                ));
            }
            let width = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
            (width, height, ImageDecodeFormat::WebP { has_alpha: false })
        }
        b"VP8L" => {
            if payload.len() < 5 || payload[0] != 0x2f {
                return Err(DesignError::Validation(
                    "invalid WebP VP8L header: missing lossless signature".to_owned(),
                ));
            }
            let header = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            if (header >> 29) != 0 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8L header: unsupported version".to_owned(),
                ));
            }
            let width = (header & 0x3FFF) + 1;
            let height = ((header >> 14) & 0x3FFF) + 1;
            let has_alpha = ((header >> 28) & 1) != 0;
            (width, height, ImageDecodeFormat::WebP { has_alpha })
        }
        b"VP8X" => {
            if payload.len() < 10 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8X header: truncated extended header".to_owned(),
                ));
            }
            let width = u32::from_le_bytes([payload[4], payload[5], payload[6], 0]) + 1;
            let height = u32::from_le_bytes([payload[7], payload[8], payload[9], 0]) + 1;
            let has_alpha =
                (payload[0] & 0x10) != 0 || webp_vp8x_has_alpha_chunk(bytes, chunk_size);
            (width, height, ImageDecodeFormat::WebP { has_alpha })
        }
        _ => {
            return Err(DesignError::Validation(
                "invalid WebP header: unrecognized first chunk".to_owned(),
            ));
        }
    };

    Ok(ImageHeaderInfo {
        width,
        height,
        decode_format,
        decoded_bytes_per_pixel: 4,
        interlaced: false,
    })
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
