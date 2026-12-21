use std::io::Cursor;

use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use tiny_skia::{ColorU8, IntSize, Mask, Pixmap};

use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, NodeRecord, Paint, PaintKind};
use crate::limits::{
    ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MemoryReservation,
    RequestMemoryBudget, estimate_image_decode_scratch_bytes, estimate_image_decode_total_bytes,
};

use super::RenderSession;
use super::surface::{alloc_budgeted_mask, alloc_budgeted_pixmap};

impl<'a> RenderSession<'a> {
    pub(super) fn touch_decoded_image_lru(&mut self, asset_hash: &str) {
        if let Some(pos) = self.decoded_image_lru.iter().position(|k| k == asset_hash) {
            self.decoded_image_lru.remove(pos);
        }
        self.decoded_image_lru.push_back(asset_hash.to_owned());
    }

    pub(super) fn evict_decoded_images_until(
        &mut self,
        needed_bytes: usize,
        cache_cap: Option<(usize, usize)>,
        pinned: Option<&str>,
    ) {
        let mut scanned = 0_usize;
        while scanned < self.decoded_image_lru.len() {
            let budget_ok = self.budget.remaining_bytes() >= needed_bytes;
            let total_ok = cache_cap.is_none_or(|(add_bytes, cap)| {
                self.decoded_images_total_bytes.saturating_add(add_bytes) <= cap
            });
            if budget_ok && total_ok {
                break;
            }
            let Some(oldest) = self.decoded_image_lru.pop_front() else {
                break;
            };
            if pinned.is_some_and(|p| p == oldest.as_str()) {
                self.decoded_image_lru.push_back(oldest);
                scanned += 1;
                continue;
            }
            if let Some((_, res)) = self.decoded_images.remove(&oldest) {
                self.decoded_images_total_bytes =
                    self.decoded_images_total_bytes.saturating_sub(res.bytes());
                drop(res);
            }
        }
    }

    pub(super) fn try_reserve_evicting(&mut self, bytes: usize) -> DesignResult<MemoryReservation> {
        if self.budget.remaining_bytes() < bytes {
            self.evict_decoded_images_until(bytes, None, None);
        }
        self.budget.try_reserve(bytes)
    }

    pub(super) fn alloc_pixmap_evicting(
        &mut self,
        width: u32,
        height: u32,
    ) -> DesignResult<(Pixmap, MemoryReservation)> {
        let bytes = usize::try_from(u64::from(width) * u64::from(height))
            .ok()
            .and_then(|p| p.checked_mul(4))
            .unwrap_or(usize::MAX);
        if self.budget.remaining_bytes() < bytes {
            self.evict_decoded_images_until(bytes, None, None);
        }
        alloc_budgeted_pixmap(&self.budget, width, height)
    }

    pub(super) fn alloc_mask_evicting(
        &mut self,
        width: u32,
        height: u32,
    ) -> DesignResult<(Mask, MemoryReservation)> {
        let bytes = usize::try_from(u64::from(width) * u64::from(height)).unwrap_or(usize::MAX);
        if self.budget.remaining_bytes() < bytes {
            self.evict_decoded_images_until(bytes, None, None);
        }
        alloc_budgeted_mask(&self.budget, width, height)
    }

    pub(super) fn run_with_image_eviction_retry<T>(
        &mut self,
        mut op: impl FnMut(&RequestMemoryBudget) -> DesignResult<T>,
    ) -> DesignResult<T> {
        match op(&self.budget) {
            Ok(val) => Ok(val),
            Err(DesignError::LimitExceeded { .. }) if !self.decoded_images.is_empty() => {
                self.evict_decoded_images_until(usize::MAX, None, None);
                op(&self.budget)
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn ensure_font_retained(&mut self, face_id: &str) -> DesignResult<bool> {
        if self.retained_fonts.contains_key(face_id) {
            return Ok(true);
        }
        if let Some(cs) = self.rasterizer.cosmic_shaper {
            let fetched = match cs.font_face_with_budget(face_id, &self.budget) {
                Ok(v) => v,
                Err(DesignError::LimitExceeded { .. }) if !self.decoded_images.is_empty() => {
                    self.evict_decoded_images_until(usize::MAX, None, None);
                    cs.font_face_with_budget(face_id, &self.budget)?
                }
                Err(err) => return Err(err),
            };
            let Some((face, res)) = fetched else {
                return Ok(false);
            };
            self.retained_fonts.insert(face_id.to_owned(), (face, res));
            return Ok(true);
        }
        let Some(face) = self.rasterizer.shaper.font_face(face_id) else {
            return Ok(false);
        };
        let res = self.try_reserve_evicting(face.bytes.len())?;
        self.retained_fonts.insert(face_id.to_owned(), (face, res));
        Ok(true)
    }

    pub(super) fn ensure_image_decoded(
        &mut self,
        asset_hash: &str,
        node_id: &str,
    ) -> DesignResult<()> {
        if self.decoded_images.contains_key(asset_hash) {
            self.touch_decoded_image_lru(asset_hash);
            return Ok(());
        }
        let Some(bytes) = self.rasterizer.assets.get_asset(asset_hash) else {
            self.emit_raster_diag(
                "MissingImageAsset",
                node_id,
                format!("missing image asset `{asset_hash}` in asset store"),
            );
            return Ok(());
        };
        let encoded_scratch_res = self.try_reserve_evicting(bytes.len())?;
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|err| DesignError::Render(format!("image format probe failed: {err}")))?;
        let Some(format) = reader.format() else {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedImageFormat".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("unrecognized image format for asset `{asset_hash}`"),
            });
            return Ok(());
        };
        if !matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
        ) {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedImageFormat".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("unsupported image format `{format:?}` for asset `{asset_hash}`"),
            });
            return Ok(());
        }
        drop(reader);

        let probed = probe_image_header(bytes);
        let decode_fmt = probed.map_or(ImageDecodeFormat::Unknown, |(fmt, _, _)| fmt);

        let mut res = if let Some((_, probed_w, probed_h)) = probed {
            if probed_w == 0 || probed_h == 0 {
                self.emit_raster_diag(
                    "MissingImageAsset",
                    node_id,
                    format!("image asset `{asset_hash}` has zero dimensions (0x0)"),
                );
                return Ok(());
            }
            if probed_w > MAX_IMAGE_EDGE || probed_h > MAX_IMAGE_EDGE {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_IMAGE_EDGE",
                    actual: u64::from(probed_w.max(probed_h)),
                    max: u64::from(MAX_IMAGE_EDGE),
                });
            }
            let probed_decoded_bytes = usize::try_from(u64::from(probed_w) * u64::from(probed_h))
                .ok()
                .and_then(|p| p.checked_mul(4))
                .unwrap_or(usize::MAX);
            if probed_decoded_bytes > MAX_IMAGE_DECODED_BYTES {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_IMAGE_DECODED_BYTES",
                    actual: probed_decoded_bytes as u64,
                    max: MAX_IMAGE_DECODED_BYTES as u64,
                });
            }
            let _total_check =
                estimate_image_decode_total_bytes(decode_fmt, probed_w, probed_h, bytes.len())
                    .ok_or(DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: u64::MAX,
                        max: self.budget.limit_bytes() as u64,
                    })?;
            let scratch_bytes =
                estimate_image_decode_scratch_bytes(decode_fmt, probed_w, probed_h, bytes.len())
                    .ok_or(DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: u64::MAX,
                        max: self.budget.limit_bytes() as u64,
                    })?;
            let peak_decode_bytes = scratch_bytes.checked_add(probed_decoded_bytes).ok_or(
                DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: u64::MAX,
                    max: self.budget.limit_bytes() as u64,
                },
            )?;
            self.evict_decoded_images_until(
                peak_decode_bytes,
                Some((probed_decoded_bytes, MAX_IMAGE_DECODED_BYTES)),
                None,
            );
            Some(self.budget.try_reserve(peak_decode_bytes)?)
        } else {
            None
        };

        let decoder = ImageReader::with_format(Cursor::new(bytes), format)
            .into_decoder()
            .map_err(|err| DesignError::Render(format!("image decoder init failed: {err}")))?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 {
            self.emit_raster_diag(
                "MissingImageAsset",
                node_id,
                format!("image asset `{asset_hash}` has zero dimensions (0x0)"),
            );
            return Ok(());
        }
        if w > MAX_IMAGE_EDGE || h > MAX_IMAGE_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_EDGE",
                actual: u64::from(w.max(h)),
                max: u64::from(MAX_IMAGE_EDGE),
            });
        }
        let decoded_bytes = usize::try_from(u64::from(w) * u64::from(h))
            .ok()
            .and_then(|p| p.checked_mul(4))
            .unwrap_or(usize::MAX);
        let native_bytes = usize::try_from(decoder.total_bytes()).unwrap_or(usize::MAX);
        if decoded_bytes > MAX_IMAGE_DECODED_BYTES || native_bytes > MAX_IMAGE_DECODED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_DECODED_BYTES",
                actual: decoded_bytes.max(native_bytes) as u64,
                max: MAX_IMAGE_DECODED_BYTES as u64,
            });
        }
        let _total_check = estimate_image_decode_total_bytes(decode_fmt, w, h, bytes.len()).ok_or(
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            },
        )?;
        let scratch_bytes = estimate_image_decode_scratch_bytes(decode_fmt, w, h, bytes.len())
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        let peak_decode_bytes = scratch_bytes
            .max(native_bytes)
            .checked_add(decoded_bytes)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;

        let mut decode_res = match res.take() {
            Some(mut existing) => {
                let extra = peak_decode_bytes.saturating_sub(existing.bytes());
                self.evict_decoded_images_until(
                    extra,
                    Some((decoded_bytes, MAX_IMAGE_DECODED_BYTES)),
                    None,
                );
                if peak_decode_bytes > existing.bytes() {
                    existing.resize(peak_decode_bytes)?;
                }
                existing
            }
            None => {
                self.evict_decoded_images_until(
                    peak_decode_bytes,
                    Some((decoded_bytes, MAX_IMAGE_DECODED_BYTES)),
                    None,
                );
                self.budget.try_reserve(peak_decode_bytes)?
            }
        };

        let pixmap = {
            let decoded = DynamicImage::from_decoder(decoder)
                .map_err(|err| DesignError::Render(format!("image decode failed: {err}")))?;
            let mut raw = decoded.into_rgba8().into_raw();
            for px in raw.as_chunks_mut::<4>().0 {
                let pm = ColorU8::from_rgba(px[0], px[1], px[2], px[3]).premultiply();
                px[0] = pm.red();
                px[1] = pm.green();
                px[2] = pm.blue();
                px[3] = pm.alpha();
            }
            let size = IntSize::from_wh(w, h).ok_or_else(|| {
                DesignError::Render("invalid decoded image dimensions".to_owned())
            })?;
            Pixmap::from_vec(raw, size).ok_or_else(|| {
                DesignError::Render("failed to wrap decoded RGBA pixmap".to_owned())
            })?
        };
        decode_res.resize(decoded_bytes)?;
        drop(encoded_scratch_res);
        self.decoded_images_total_bytes = self
            .decoded_images_total_bytes
            .saturating_add(decode_res.bytes());
        self.decoded_images
            .insert(asset_hash.to_owned(), (pixmap, decode_res));
        self.touch_decoded_image_lru(asset_hash);
        Ok(())
    }
}

fn probe_image_header(bytes: &[u8]) -> Option<(ImageDecodeFormat, u32, u32)> {
    const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if bytes.len() >= 24 && bytes[0..8] == PNG_SIG && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((ImageDecodeFormat::Png, w, h));
    }

    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut pos = 2_usize;
        while pos < bytes.len() {
            if bytes[pos] != 0xFF {
                pos += 1;
                continue;
            }
            while pos < bytes.len() && bytes[pos] == 0xFF {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            let marker = bytes[pos];
            pos += 1;
            if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
                continue;
            }
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if pos + 2 > bytes.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
            if seg_len < 2 || pos + seg_len > bytes.len() {
                break;
            }
            let is_sof_baseline = matches!(
                marker,
                0xC0 | 0xC1 | 0xC3 | 0xC5 | 0xC7 | 0xC9 | 0xCB | 0xCD | 0xCF
            );
            let is_sof_progressive = matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE);
            if (is_sof_baseline || is_sof_progressive) && seg_len >= 7 {
                let h = u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]);
                let w = u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]);
                return Some((
                    ImageDecodeFormat::Jpeg {
                        progressive: is_sof_progressive,
                    },
                    u32::from(w),
                    u32::from(h),
                ));
            }
            pos += seg_len;
        }
    }

    if bytes.len() >= 16 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let fourcc = &bytes[12..16];
        if fourcc == b"VP8 "
            && bytes.len() >= 30
            && (bytes[20] & 0x01) == 0
            && bytes[23] == 0x9D
            && bytes[24] == 0x01
            && bytes[25] == 0x2A
        {
            let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            return Some((ImageDecodeFormat::WebP { has_alpha: false }, w, h));
        }
        if fourcc == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2F {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            let has_alpha = ((bits >> 28) & 1) != 0;
            return Some((ImageDecodeFormat::WebP { has_alpha }, w, h));
        }
        if fourcc == b"VP8X" && bytes.len() >= 30 {
            let has_alpha = (bytes[20] & 0x10) != 0;
            let w =
                (u32::from(bytes[24]) | (u32::from(bytes[25]) << 8) | (u32::from(bytes[26]) << 16))
                    + 1;
            let h =
                (u32::from(bytes[27]) | (u32::from(bytes[28]) << 8) | (u32::from(bytes[29]) << 16))
                    + 1;
            return Some((ImageDecodeFormat::WebP { has_alpha }, w, h));
        }
    }

    None
}

pub(super) fn paint_image_asset_hash(paint: &Paint) -> Option<&str> {
    match &paint.kind {
        PaintKind::Image { asset_hash, .. } => Some(asset_hash.as_str()),
        PaintKind::Video {
            poster_hash: Some(hash),
            ..
        } => Some(hash.as_str()),
        _ => None,
    }
}

pub(super) fn emit_unsupported_paint_diagnostic(
    paint: &Paint,
    node_id: &str,
    has_drawn_path: bool,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) {
    if !paint.visible || paint.opacity <= 0.0 {
        return;
    }
    match &paint.kind {
        PaintKind::Pattern { .. } => {
            diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: "pattern paint is unsupported during rasterization".to_owned(),
            });
        }
        PaintKind::Video { .. } => {
            let message = if has_drawn_path {
                "video paint rendered via static poster fallback".to_owned()
            } else {
                "video paint has no decodable poster; skipped".to_owned()
            };
            diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message,
            });
        }
        PaintKind::Custom { kind, .. } => {
            diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("custom paint `{kind}` is unsupported during rasterization"),
            });
        }
        _ => {}
    }
}

pub(super) fn collect_node_paint_diagnostics(
    node: &NodeRecord,
    include_fills: bool,
    include_strokes: bool,
    diagnostics: &mut Vec<CapabilityDiagnostic>,
) {
    if include_fills {
        for fill in &node.fills {
            emit_unsupported_paint_diagnostic(fill, node.id.as_str(), false, diagnostics);
        }
    }
    if include_strokes {
        for stroke in &node.strokes {
            emit_unsupported_paint_diagnostic(&stroke.paint, node.id.as_str(), false, diagnostics);
        }
    }
}
