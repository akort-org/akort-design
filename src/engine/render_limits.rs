use std::io::{Cursor, Read as _};

use image::{ImageFormat, ImageReader};

use crate::error::{DesignError, DesignResult};
use crate::fs_section::design_from_io;
use crate::ir::{AkDesignDocument, AssetSourceHandle, AssetStore, ResolvedView};
use crate::limits::{
    DesignLimits, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MAX_IMAGE_ENCODED_BYTES,
};
use crate::raster::{
    PixelLimit, RasterOptions, compute_page_crop_bounds, pixel_limit, resolve_standalone_target,
};

use super::{RenderRequest, resolve_target_node_id};

pub(crate) fn enforce_render_limits_before_raster(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    assets: &AssetStore,
    node_id: Option<&str>,
    req: &RenderRequest,
    limits: &DesignLimits,
) -> DesignResult<()> {
    if !req.scale.is_finite() || req.scale <= 0.0 {
        return Err(DesignError::InvalidParams(format!(
            "invalid raster scale {}: expected finite positive number",
            req.scale
        )));
    }
    let (_, _, base_w, base_h) = if let Some(raw) = node_id {
        let target_id = resolve_target_node_id(doc, resolved, raw)?;
        if let Some(page) = doc.pages.iter().find(|p| p.id == target_id) {
            compute_page_crop_bounds(doc, resolved, page)
        } else {
            let target = resolve_standalone_target(doc, resolved, &target_id)
                .ok_or_else(|| DesignError::NotFound(format!("node `{target_id}` not found")))?;
            target.crop_bounds
        }
    } else {
        let page = doc.pages.first().ok_or_else(|| {
            DesignError::NotFound("document contains no pages to render".to_owned())
        })?;
        compute_page_crop_bounds(doc, resolved, page)
    };
    let (px_w, px_h, _) = RasterOptions {
        scale: req.scale,
        max_edge: req.max_edge,
        ..RasterOptions::default()
    }
    .surface_size(base_w.max(1.0), base_h.max(1.0))?;
    if px_w > limits.max_render_edge || px_h > limits.max_render_edge {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(px_w.max(px_h)),
            max: u64::from(limits.max_render_edge),
        });
    }
    let of_backend = pixel_limit(req.backend);
    let limit = if limits.max_render_pixels < of_backend.max {
        PixelLimit {
            max: limits.max_render_pixels,
            ..PixelLimit::GPU
        }
    } else {
        of_backend
    };
    limit.check([px_w, px_h])?;
    enforce_image_limits(assets, limits)
}

const IMAGE_HEADER_PREFIX_BYTES: u64 = 64 * 1024;

struct ImageHeader {
    width: u32,
    height: u32,
    /// Non-interlaced PNGs are box-reduced by a power of two while decoding.
    reducible: bool,
}

fn enforce_image_limits(assets: &AssetStore, limits: &DesignLimits) -> DesignResult<()> {
    if limits.max_image_edge >= MAX_IMAGE_EDGE
        && limits.max_image_decoded_bytes >= MAX_IMAGE_DECODED_BYTES
    {
        return Ok(());
    }
    for bytes in assets.blobs.values() {
        if let Some(header) = probe_image_header(bytes) {
            enforce_image_header_limits(&header, limits)?;
        }
    }
    for (hash, source) in &assets.lazy_sources {
        if !assets.blobs.contains_key(hash)
            && let Some(header) = probe_streamed_image_header(source)?
        {
            enforce_image_header_limits(&header, limits)?;
        }
    }
    Ok(())
}

fn probe_image_header(bytes: &[u8]) -> Option<ImageHeader> {
    const PNG_INTERLACE_OFFSET: usize = 28;
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) {
        return None;
    }
    let (width, height) = reader.into_dimensions().ok()?;
    (width > 0 && height > 0).then(|| ImageHeader {
        width,
        height,
        reducible: format == ImageFormat::Png && bytes.get(PNG_INTERLACE_OFFSET) == Some(&0),
    })
}

/// Grows the prefix only when metadata pushes the dimensions past it.
fn probe_streamed_image_header(source: &AssetSourceHandle) -> DesignResult<Option<ImageHeader>> {
    let max = MAX_IMAGE_ENCODED_BYTES as u64;
    let mut reader = source.open()?.reader;
    let mut prefix = Vec::new();
    let mut target = IMAGE_HEADER_PREFIX_BYTES;
    loop {
        let wanted = target - prefix.len() as u64;
        let read = reader
            .by_ref()
            .take(wanted)
            .read_to_end(&mut prefix)
            .map_err(design_from_io)?;
        let header = probe_image_header(&prefix);
        if header.is_some() || (read as u64) < wanted {
            return Ok(header);
        }
        if target >= max {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_ENCODED_BYTES",
                actual: source.byte_len(),
                max,
            });
        }
        target = target.saturating_mul(2).min(max);
    }
}

fn enforce_image_header_limits(header: &ImageHeader, limits: &DesignLimits) -> DesignResult<()> {
    let edge = header.width.max(header.height);
    if edge > limits.max_image_edge {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_EDGE",
            actual: u64::from(edge),
            max: u64::from(limits.max_image_edge),
        });
    }
    let max = limits.max_image_decoded_bytes as u64;
    let decoded_at = |shift: u32| {
        u64::from(header.width.div_ceil(1 << shift))
            .saturating_mul(u64::from(header.height.div_ceil(1 << shift)))
            .saturating_mul(4)
    };
    let max_shift = if header.reducible { edge.ilog2() } else { 0 };
    if (0..=max_shift).any(|shift| decoded_at(shift) <= max) {
        return Ok(());
    }
    Err(DesignError::LimitExceeded {
        limit: "MAX_IMAGE_DECODED_BYTES",
        actual: decoded_at(0),
        max,
    })
}

#[cfg(test)]
#[path = "image_limit_tests.rs"]
mod image_limit_tests;
