use std::io::Cursor;

use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use tiny_skia::{
    BlendMode as SkiaBlendMode, ColorU8, FillRule, FilterQuality, IntSize, Mask, Path, Pixmap,
    PixmapPaint, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, CapabilityDiagnostic, GradientStop, ImageScaleMode, Paint, PaintKind};
use crate::limits::{
    ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MemoryReservation,
    RequestMemoryBudget, estimate_image_decode_scratch_bytes, estimate_image_decode_total_bytes,
};
use crate::raster::display_list::record_icons::icon_usvg_options;
use crate::raster::display_list::{DisplayList, InlineImage, ResolvedPaint, StopRange};
use crate::raster::{alloc_budgeted_mask, alloc_budgeted_pixmap, paint};

use super::CpuTinySkiaBackend;

const CPU_IMAGE_CACHE_CAP_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) struct PaintGeometry<'p> {
    pub(super) path: &'p Path,
    pub(super) fill_rule: FillRule,
    pub(super) transform: Transform,
    pub(super) node_size: [f32; 2],
}

pub(crate) type DecodedImage = (Pixmap, MemoryReservation);

/// Why well-formed input was not decoded; limits and corrupt data are errors instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageRejection {
    UnsupportedFormat(ImageFormat),
    UnrecognizedFormat,
    ZeroDimensions,
}

impl CpuTinySkiaBackend<'_> {
    fn touch_decoded_image_lru(&mut self, asset_hash: &str) {
        if let Some(pos) = self.decoded_image_lru.iter().position(|k| k == asset_hash) {
            self.decoded_image_lru.remove(pos);
        }
        self.decoded_image_lru.push_back(asset_hash.to_owned());
    }

    fn evict_images_while(&mut self, pinned: Option<&str>, over_limit: impl Fn(&Self) -> bool) {
        let mut scanned = 0_usize;
        while scanned < self.decoded_image_lru.len() && over_limit(self) {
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
            }
        }
    }

    fn make_image_cache_room(&mut self, add_bytes: usize) {
        self.evict_images_while(None, |backend| {
            backend.decoded_images_total_bytes.saturating_add(add_bytes) > CPU_IMAGE_CACHE_CAP_BYTES
        });
    }

    pub(super) fn make_room(&mut self, needed_bytes: usize, pinned: Option<&str>) {
        if self.budget.remaining_bytes() < needed_bytes {
            self.boolean_cache = None;
        }
        if self.budget.remaining_bytes() < needed_bytes {
            self.clear_stroke_cache();
        }
        self.evict_images_while(pinned, |backend| {
            backend.budget.remaining_bytes() < needed_bytes
        });
    }

    pub(super) fn try_reserve_evicting(&mut self, bytes: usize) -> DesignResult<MemoryReservation> {
        self.make_room(bytes, None);
        self.budget.try_reserve(bytes)
    }

    pub(super) fn alloc_pixmap_evicting(
        &mut self,
        w: u32,
        h: u32,
    ) -> DesignResult<(Pixmap, MemoryReservation)> {
        self.make_room(rgba_bytes(w, h), None);
        alloc_budgeted_pixmap(&self.budget, w, h)
    }

    pub(super) fn alloc_mask_evicting(
        &mut self,
        w: u32,
        h: u32,
    ) -> DesignResult<(Mask, MemoryReservation)> {
        let bytes = usize::try_from(u64::from(w) * u64::from(h)).unwrap_or(usize::MAX);
        self.make_room(bytes, None);
        alloc_budgeted_mask(&self.budget, w, h)
    }

    pub(super) fn run_with_eviction_retry<T>(
        &mut self,
        mut op: impl FnMut(&RequestMemoryBudget) -> DesignResult<T>,
    ) -> DesignResult<T> {
        let has_evictable = self.boolean_cache.is_some()
            || !self.stroke_cache.is_empty()
            || !self.decoded_images.is_empty();
        match op(&self.budget) {
            Err(DesignError::LimitExceeded { .. }) if has_evictable => {
                self.make_room(usize::MAX, None);
                op(&self.budget)
            }
            result => result,
        }
    }

    pub(super) fn push_diag(&mut self, code: &str, node_id: Option<&str>, message: String) {
        self.diagnostics.push(CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: node_id.map(str::to_owned),
            message,
        });
    }

    /// Checks every decode limit and returns `(decoded_bytes, peak_decode_bytes)`.
    fn checked_decode_bytes(
        &self,
        format: ImageDecodeFormat,
        (w, h): (u32, u32),
        encoded_len: usize,
        native_bytes: usize,
    ) -> DesignResult<(usize, usize)> {
        if w > MAX_IMAGE_EDGE || h > MAX_IMAGE_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_EDGE",
                actual: u64::from(w.max(h)),
                max: u64::from(MAX_IMAGE_EDGE),
            });
        }
        let decoded_bytes = rgba_bytes(w, h);
        if decoded_bytes > MAX_IMAGE_DECODED_BYTES || native_bytes > MAX_IMAGE_DECODED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_DECODED_BYTES",
                actual: decoded_bytes.max(native_bytes) as u64,
                max: MAX_IMAGE_DECODED_BYTES as u64,
            });
        }
        let peak_decode_bytes = estimate_image_decode_total_bytes(format, w, h, encoded_len)
            .and_then(|_| estimate_image_decode_scratch_bytes(format, w, h, encoded_len))
            .and_then(|scratch| scratch.max(native_bytes).checked_add(decoded_bytes))
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        Ok((decoded_bytes, peak_decode_bytes))
    }

    /// Decodes PNG/JPEG/WebP bytes to premultiplied RGBA; the reservation covers the pixmap.
    pub(crate) fn decode_image(
        &mut self,
        bytes: &[u8],
        make_cache_room: bool,
    ) -> DesignResult<Result<DecodedImage, ImageRejection>> {
        let encoded_scratch_res = self.try_reserve_evicting(bytes.len())?;
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|err| DesignError::Render(format!("image format probe failed: {err}")))?;
        let format = match reader.format() {
            Some(f @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)) => f,
            Some(f) => return Ok(Err(ImageRejection::UnsupportedFormat(f))),
            None => return Ok(Err(ImageRejection::UnrecognizedFormat)),
        };
        drop(reader);

        let probed = probe_image_header(bytes);
        let decode_fmt = probed.map_or(ImageDecodeFormat::Unknown, |(fmt, _, _)| fmt);

        let probed_res = if let Some((_, probed_w, probed_h)) = probed {
            if probed_w == 0 || probed_h == 0 {
                return Ok(Err(ImageRejection::ZeroDimensions));
            }
            let (probed_decoded_bytes, peak_decode_bytes) =
                self.checked_decode_bytes(decode_fmt, (probed_w, probed_h), bytes.len(), 0)?;
            if make_cache_room {
                self.make_image_cache_room(probed_decoded_bytes);
            }
            Some(self.try_reserve_evicting(peak_decode_bytes)?)
        } else {
            None
        };

        let decoder = ImageReader::with_format(Cursor::new(bytes), format)
            .into_decoder()
            .map_err(|err| DesignError::Render(format!("image decoder init failed: {err}")))?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 {
            return Ok(Err(ImageRejection::ZeroDimensions));
        }
        let native_bytes = usize::try_from(decoder.total_bytes()).unwrap_or(usize::MAX);
        let (decoded_bytes, peak_decode_bytes) =
            self.checked_decode_bytes(decode_fmt, (w, h), bytes.len(), native_bytes)?;

        if make_cache_room {
            self.make_image_cache_room(decoded_bytes);
        }
        let mut decode_res = match probed_res {
            Some(mut existing) => {
                if peak_decode_bytes > existing.bytes() {
                    self.make_room(peak_decode_bytes - existing.bytes(), None);
                    existing.resize(peak_decode_bytes)?;
                }
                existing
            }
            None => self.try_reserve_evicting(peak_decode_bytes)?,
        };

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
        let size = IntSize::from_wh(w, h)
            .ok_or_else(|| DesignError::Render("invalid decoded image dimensions".to_owned()))?;
        let pixmap = Pixmap::from_vec(raw, size)
            .ok_or_else(|| DesignError::Render("failed to wrap decoded RGBA pixmap".to_owned()))?;
        decode_res.resize(decoded_bytes)?;
        drop(encoded_scratch_res);
        Ok(Ok((pixmap, decode_res)))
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
        let Some(bytes) = self.assets.get_asset(asset_hash) else {
            let message = format!("missing image asset `{asset_hash}` in asset store");
            self.push_diag("MissingImageAsset", Some(node_id), message);
            return Ok(());
        };
        let (pixmap, decode_res) = match self.decode_image(bytes, true)? {
            Ok(decoded) => decoded,
            Err(rejection) => {
                let (code, message) = match rejection {
                    ImageRejection::UnsupportedFormat(f) => (
                        "UnsupportedImageFormat",
                        format!("unsupported image format `{f:?}` for asset `{asset_hash}`"),
                    ),
                    ImageRejection::UnrecognizedFormat => (
                        "UnsupportedImageFormat",
                        format!("unrecognized image format for asset `{asset_hash}`"),
                    ),
                    ImageRejection::ZeroDimensions => (
                        "MissingImageAsset",
                        format!("image asset `{asset_hash}` has zero dimensions (0x0)"),
                    ),
                };
                self.push_diag(code, Some(node_id), message);
                return Ok(());
            }
        };
        self.decoded_images_total_bytes = self
            .decoded_images_total_bytes
            .saturating_add(decode_res.bytes());
        self.decoded_images
            .insert(asset_hash.to_owned(), (pixmap, decode_res));
        self.touch_decoded_image_lru(asset_hash);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_paint_fill(
        &mut self,
        dl: &DisplayList,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        geom: PaintGeometry<'_>,
        paint: &ResolvedPaint,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> DesignResult<()> {
        if opacity <= 0.0 {
            return Ok(());
        }
        let ir_paint = Paint {
            visible: true,
            opacity,
            blend_mode,
            kind: resolved_paint_kind(dl, paint)?,
        };
        let (asset_hash, node_id) = match paint {
            ResolvedPaint::Image {
                asset_hash,
                node_id,
                ..
            } => (Some(asset_hash.as_str()), node_id.as_str()),
            _ => (None, ""),
        };
        if let Some(hash) = asset_hash {
            self.ensure_image_decoded(hash, node_id)?;
        }
        let canvas_pixels = (target.width() as usize).saturating_mul(target.height() as usize);
        let paint_scratch = match &ir_paint.kind {
            PaintKind::Image {
                scale_mode,
                filters,
                ..
            } => {
                let img_bytes = asset_hash
                    .and_then(|h| self.decoded_images.get(h))
                    .map_or(0, |(_, r)| r.bytes());
                let filter_bytes = if filters.is_some() { img_bytes } else { 0 };
                let is_fit = *scale_mode == ImageScaleMode::Fit;
                filter_bytes.saturating_add(if is_fit { canvas_pixels } else { 0 })
            }
            PaintKind::GradientAngular { .. } | PaintKind::GradientDiamond { .. } => {
                canvas_pixels.saturating_mul(5)
            }
            _ => 0,
        };
        let is_custom_blend = paint::is_custom_blend_mode(blend_mode);
        let blend_scratch = usize::from(is_custom_blend) * target.data().len();
        self.make_room(paint_scratch.saturating_add(blend_scratch), asset_hash);

        let img_ref = asset_hash.and_then(|h| self.decoded_images.get(h).map(|(p, _)| p));
        if matches!(ir_paint.kind, PaintKind::Video { .. }) && img_ref.is_none() {
            let message = "video paint has no decodable poster; skipped".to_owned();
            self.push_diag("UnsupportedPaintDiagnostic", Some(node_id), message);
            return Ok(());
        }
        let mut fill_target = paint::FillTarget {
            pixmap: target,
            path: geom.path,
            fill_rule: geom.fill_rule,
            transform: geom.transform,
            node_w: geom.node_size[0],
            node_h: geom.node_size[1],
            clip_mask: clip,
            budget: &self.budget,
        };
        paint::paint_fill(
            &mut fill_target,
            &ir_paint,
            node_id,
            img_ref,
            &mut self.diagnostics,
        )
    }

    pub(super) fn draw_svg_icon(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        tinted_svg: &str,
        transform: Transform,
        svg_size: [f32; 2],
        node_size: [f32; 2],
    ) -> DesignResult<()> {
        let tree = match usvg::Tree::from_str(tinted_svg, &icon_usvg_options()) {
            Ok(tree) => tree,
            Err(err) => {
                let message = format!("failed to parse SVG for icon: {err}");
                self.push_diag("IconRenderFallback", None, message);
                return Ok(());
            }
        };
        let [svg_w, svg_h] = svg_size;
        if !svg_w.is_finite() || !svg_h.is_finite() || svg_w <= 0.0 || svg_h <= 0.0 {
            let message = format!("icon SVG has non-positive dimensions ({svg_w}x{svg_h})");
            self.push_diag("IconRenderFallback", None, message);
            return Ok(());
        }

        let scale_to_box =
            Transform::from_scale(node_size[0].max(1.0) / svg_w, node_size[1].max(1.0) / svg_h);
        let full_ts = transform.pre_concat(scale_to_box);

        if clip.is_none() {
            return self.render_icon_tree(&tree, full_ts, target);
        }

        let (mut scratch, _res) = self.alloc_pixmap_evicting(target.width(), target.height())?;
        self.render_icon_tree(&tree, full_ts, &mut scratch)?;
        let pp = PixmapPaint {
            opacity: 1.0,
            blend_mode: SkiaBlendMode::SourceOver,
            quality: FilterQuality::Nearest,
        };
        target.draw_pixmap(0, 0, scratch.as_ref(), &pp, Transform::identity(), clip);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_inline_image(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        image: &InlineImage,
        transform: Transform,
        node_size: [f32; 2],
        blend_mode: BlendMode,
        opacity: f32,
    ) -> DesignResult<()> {
        let _ = (
            target, clip, image, transform, node_size, blend_mode, opacity,
        );
        Err(DesignError::UnsupportedFeature(
            "inline images are not supported by the CPU renderer yet".to_owned(),
        ))
    }
}

fn rgba_bytes(w: u32, h: u32) -> usize {
    usize::try_from(u64::from(w) * u64::from(h))
        .ok()
        .and_then(|p| p.checked_mul(4))
        .unwrap_or(usize::MAX)
}

fn resolved_stops(dl: &DisplayList, range: StopRange) -> DesignResult<Vec<GradientStop>> {
    let packed = dl.stops(range);
    if usize::try_from(range.len) != Ok(packed.len()) {
        return Err(DesignError::Internal(format!(
            "display list gradient stop range {}+{} is out of bounds",
            range.start, range.len
        )));
    }
    Ok(packed
        .iter()
        .map(|stop| GradientStop {
            position: stop.position,
            color: stop.color,
            token_ref: None,
        })
        .collect())
}

fn resolved_paint_kind(dl: &DisplayList, paint: &ResolvedPaint) -> DesignResult<PaintKind> {
    Ok(match paint {
        ResolvedPaint::Solid(color) => PaintKind::Solid {
            color: *color,
            token_ref: None,
        },
        ResolvedPaint::LinearGradient { stops, transform } => PaintKind::GradientLinear {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
        },
        ResolvedPaint::RadialGradient { stops, transform } => PaintKind::GradientRadial {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
        },
        ResolvedPaint::AngularGradient { stops, transform } => PaintKind::GradientAngular {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
        },
        ResolvedPaint::DiamondGradient { stops, transform } => PaintKind::GradientDiamond {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
        },
        ResolvedPaint::Image {
            asset_hash,
            is_video_poster: true,
            ..
        } => PaintKind::Video {
            video_hash: String::new(),
            poster_hash: Some(asset_hash.clone()),
        },
        ResolvedPaint::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
            ..
        } => PaintKind::Image {
            asset_hash: asset_hash.clone(),
            scale_mode: *scale_mode,
            image_transform: *image_transform,
            scaling_factor: *scaling_factor,
            filters: *filters,
        },
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Transform2D;
    use crate::raster::cpu::CpuReplayParams;
    use crate::raster::display_list::{DisplayListBuilder, PaintCmd};
    use crate::traits::AssetLookup;

    struct NoAssets;

    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    #[test]
    fn inline_images_fail_loudly_instead_of_being_skipped() {
        let budget = RequestMemoryBudget::new(64 * 1024);
        let mut builder =
            DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone()).unwrap();
        builder
            .push_cmd(PaintCmd::DrawInlineImage {
                image: InlineImage::new(1, 1, vec![255; 4]).unwrap(),
                transform: Transform2D::identity(),
                node_size: [4.0, 4.0],
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        let params = CpuReplayParams {
            viewport_ts: Transform::identity(),
            eff_scale: 1.0,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        let mut target = Pixmap::new(4, 4).unwrap();
        let result = CpuTinySkiaBackend::new(&NoAssets, budget).replay_into_pixmap(
            &builder.finish(),
            &mut target,
            params,
            &mut Vec::new(),
        );
        assert!(matches!(result, Err(DesignError::UnsupportedFeature(_))));
    }
}
