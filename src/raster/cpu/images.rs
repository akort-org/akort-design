mod thumbnail;

use std::io::{self, Cursor, Read};

use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use tiny_skia::{
    BlendMode as SkiaBlendMode, ColorU8, FillRule, FilterQuality, IntSize, Mask, Path, PathBuilder,
    Pixmap, PixmapPaint, Rect, Transform,
};

use crate::assets::png_budget::{ImageReduction, StreamedPng, decode_png_stream};
use crate::error::{DesignError, DesignResult};
use crate::fs_section::design_from_io;
use crate::ir::{
    AssetStream, BlendMode, CapabilityDiagnostic, GradientStop, ImageScaleMode, Paint, PaintKind,
};
use crate::limits::{
    DesignLimits, ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE,
    MAX_IMAGE_ENCODED_BYTES, MemoryReservation, RequestMemoryBudget,
    estimate_image_decode_scratch_bytes, estimate_image_decode_total_bytes,
};
use crate::raster::display_list::record_icons::icon_usvg_options;
use crate::raster::display_list::{DisplayList, InlineImage, ResolvedPaint, StopRange};
use crate::raster::{
    alloc_budgeted_mask, alloc_budgeted_pixmap, paint, push_diagnostic_dedup_into,
};

use super::CpuTinySkiaBackend;
#[cfg(all(test, feature = "gpu"))]
pub(crate) use tests::assets as test_assets;

const CPU_IMAGE_CACHE_CAP_BYTES: usize = 64 * 1024 * 1024;
/// Bytes of a PNG up to and including the interlace method in its IHDR.
const PNG_HEADER_LEN: usize = 29;

#[derive(Debug, Clone, Copy)]
pub(super) struct PaintGeometry<'p> {
    pub(super) path: &'p Path,
    pub(super) fill_rule: FillRule,
    pub(super) transform: Transform,
    pub(super) node_size: [f32; 2],
    pub(super) rows: Option<(u32, u32)>,
}

pub(crate) type DecodedImage = (Pixmap, MemoryReservation);

/// Why well-formed input was not decoded; limits and corrupt data are errors instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageRejection {
    UnsupportedFormat(ImageFormat),
    UnrecognizedFormat,
    ZeroDimensions,
}

/// The pixels of an image asset; `reduction` tells when they are fewer than those of its source.
#[derive(Debug)]
pub(crate) struct DecodedAsset {
    pub(crate) pixmap: Pixmap,
    pub(crate) reservation: MemoryReservation,
    pub(crate) reduction: Option<ImageReduction>,
}

/// An asset read to its end; only a PNG can be decoded while it is read.
enum StreamedAsset {
    Png(StreamedPng),
    Encoded(Vec<u8>, MemoryReservation),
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
            if let Some(evicted) = self.decoded_images.remove(&oldest) {
                self.decoded_images_total_bytes = self
                    .decoded_images_total_bytes
                    .saturating_sub(evicted.reservation.bytes());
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

    /// Decodes an asset for either backend; a diagnostic means that it is missing or not a supported image.
    pub(crate) fn decode_image_asset(
        &mut self,
        asset_hash: &str,
        node_id: &str,
        make_cache_room: bool,
    ) -> DesignResult<Result<DecodedAsset, CapabilityDiagnostic>> {
        let assets = self.assets;
        let in_memory = assets.get_asset(asset_hash);
        if let Some(bytes) = in_memory.filter(|bytes| !is_png_over_caps(bytes)) {
            let decoded = self.decode_image(bytes, make_cache_room)?;
            return Ok(unreduced_asset(decoded, asset_hash, node_id));
        }
        let streamed = self.run_with_eviction_retry(|budget| {
            let stream = assets.open_asset(asset_hash)?;
            stream
                .map(|stream| read_asset_stream(stream, budget))
                .transpose()
        })?;
        match streamed {
            None => Ok(Err(CapabilityDiagnostic {
                code: "MissingImageAsset".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("missing image asset `{asset_hash}` in asset store"),
            })),
            Some(StreamedAsset::Png(png)) => {
                if make_cache_room {
                    self.make_image_cache_room(png.reservation.bytes());
                }
                let pixmap = IntSize::from_wh(png.width, png.height)
                    .and_then(|size| Pixmap::from_vec(png.pixels, size))
                    .ok_or_else(|| {
                        DesignError::Render("failed to wrap streamed PNG pixmap".to_owned())
                    })?;
                Ok(Ok(DecodedAsset {
                    pixmap,
                    reservation: png.reservation,
                    reduction: png.reduction,
                }))
            }
            Some(StreamedAsset::Encoded(bytes, reservation)) => {
                // `decode_image` charges the encoded bytes itself.
                drop(reservation);
                let decoded = self.decode_image(&bytes, make_cache_room)?;
                Ok(unreduced_asset(decoded, asset_hash, node_id))
            }
        }
    }

    pub(super) fn ensure_image_decoded(
        &mut self,
        asset_hash: &str,
        node_id: &str,
    ) -> DesignResult<()> {
        if !self.decoded_images.contains_key(asset_hash) {
            match self.decode_image_asset(asset_hash, node_id, true)? {
                Ok(decoded) => {
                    self.decoded_images_total_bytes = self
                        .decoded_images_total_bytes
                        .saturating_add(decoded.reservation.bytes());
                    self.decoded_images.insert(asset_hash.to_owned(), decoded);
                }
                Err(diagnostic) => {
                    self.diagnostics.push(diagnostic);
                    return Ok(());
                }
            }
        }
        self.touch_decoded_image_lru(asset_hash);
        // Every node that draws the image reports the reduction, also on a cache hit.
        if let Some(reduction) = self.image_reduction(asset_hash) {
            let diagnostic = reduction.diagnostic(asset_hash, Some(node_id));
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        Ok(())
    }

    fn image_reduction(&self, asset_hash: &str) -> Option<ImageReduction> {
        self.decoded_images.get(asset_hash)?.reduction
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
        let mut ir_paint = Paint {
            visible: true,
            opacity,
            blend_mode,
            kind: resolved_paint_kind(dl, paint)?,
        };
        let (image_hash, node_id) = match paint {
            ResolvedPaint::Image {
                asset_hash,
                node_id,
                ..
            } => (Some(asset_hash.as_str()), node_id.as_str()),
            _ => (None, ""),
        };
        let (mut thumbnail, mut unusable_thumbnail) = (None, None);
        if let Some(hash) = image_hash.filter(|_| !ir_paint.kind.repeats_image()) {
            let assets = self.assets;
            let coverage_ts = Self::thumbnail_coverage_ts(geom.transform, self.samples_per_px);
            let choice = self.run_with_eviction_retry(|budget| {
                Self::thumbnail_choice(assets, budget, hash, node_id, |size| {
                    ir_paint
                        .kind
                        .thumbnail_covers(geom.node_size, coverage_ts, size)
                })
            })?;
            match choice {
                Ok(chosen) => thumbnail = chosen,
                Err(diagnostic) => unusable_thumbnail = Some(diagnostic),
            }
        }
        let asset_hash = thumbnail.as_deref().or(image_hash);
        if let Some(hash) = asset_hash {
            self.ensure_image_decoded(hash, node_id)?;
            if let PaintKind::Image { scaling_factor, .. } = &mut ir_paint.kind {
                *scaling_factor = tile_scaling_factor(*scaling_factor, self.image_reduction(hash));
            }
        }
        let is_minified = asset_hash
            .and_then(|hash| self.decoded_images.get(hash))
            .is_some_and(|image| {
                let size = [image.pixmap.width() as f32, image.pixmap.height() as f32];
                ir_paint
                    .kind
                    .is_minified(geom.node_size, geom.transform, size)
            });
        if is_minified && let Some(diagnostic) = unusable_thumbnail {
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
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
                    .map_or(0, |image| image.reservation.bytes());
                let filter_bytes = if filters.is_some() { img_bytes } else { 0 };
                let is_fit = *scale_mode == ImageScaleMode::Fit;
                filter_bytes.saturating_add(if is_fit { canvas_pixels } else { 0 })
            }
            PaintKind::GradientAngular { .. } | PaintKind::GradientDiamond { .. } => {
                canvas_pixels.saturating_mul(5)
            }
            _ => 0,
        };
        let has_image = asset_hash.is_some_and(|hash| self.decoded_images.contains_key(hash));
        let taps_scratch = if has_image {
            canvas_pixels.saturating_mul(4)
        } else {
            0
        };
        let paint_scratch = paint_scratch.saturating_add(taps_scratch);
        let blend_scratch = blend_scratch_bytes(blend_mode, target);
        self.make_room(paint_scratch.saturating_add(blend_scratch), asset_hash);

        let img_ref = asset_hash.and_then(|h| self.decoded_images.get(h).map(|i| &i.pixmap));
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
            rows: geom.rows,
            budget: &self.budget,
        };
        // Figma reads paint images with nearest taps at every scale.
        let uses_four_taps = true;
        paint::paint_fill(
            &mut fill_target,
            &ir_paint,
            node_id,
            img_ref,
            uses_four_taps,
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

    /// Stretches `image` over `node_size`, with the early-outs of the GPU backend.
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
        let [node_w, node_h] = node_size;
        let invertible = transform.invert().is_some_and(|ts| ts.is_finite());
        if opacity <= 0.0 || node_w <= 0.0 || node_h <= 0.0 || !invertible {
            return Ok(());
        }
        let Some(area) = Rect::from_xywh(0.0, 0.0, node_w, node_h) else {
            return Ok(());
        };
        let (mut pixmap, _res) = self.alloc_pixmap_evicting(image.width(), image.height())?;
        pixmap.data_mut().copy_from_slice(image.rgba());
        self.make_room(blend_scratch_bytes(blend_mode, target), None);

        // A crop without a transform stretches the whole image over the node box.
        let ir_paint = Paint {
            visible: true,
            opacity,
            blend_mode,
            kind: PaintKind::Image {
                asset_hash: String::new(),
                scale_mode: ImageScaleMode::Crop,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
            },
        };
        let mut fill_target = paint::FillTarget {
            pixmap: target,
            path: &PathBuilder::from_rect(area),
            fill_rule: FillRule::Winding,
            transform,
            node_w,
            node_h,
            clip_mask: clip,
            rows: None,
            budget: &self.budget,
        };
        // Only paint images use the taps; inline images keep one filtered sample per pixel.
        let uses_four_taps = false;
        paint::paint_fill(
            &mut fill_target,
            &ir_paint,
            "",
            Some(&pixmap),
            uses_four_taps,
            &mut self.diagnostics,
        )
    }
}

/// Tiles are sized in source pixels, so each pixel of a reduced image counts `factor` times.
pub(crate) fn tile_scaling_factor(scaling_factor: f32, reduction: Option<ImageReduction>) -> f32 {
    let Some(reduction) = reduction else {
        return scaling_factor;
    };
    let is_valid = scaling_factor.is_finite() && scaling_factor > 0.0;
    (if is_valid { scaling_factor } else { 1.0 }) * reduction.factor as f32
}

fn blend_scratch_bytes(blend_mode: BlendMode, target: &Pixmap) -> usize {
    usize::from(paint::is_custom_blend_mode(blend_mode)) * target.data().len()
}

/// Wraps the result of `decode_image`, which never reduces, and words its rejections.
fn unreduced_asset(
    decoded: Result<DecodedImage, ImageRejection>,
    asset_hash: &str,
    node_id: &str,
) -> Result<DecodedAsset, CapabilityDiagnostic> {
    let rejection = match decoded {
        Ok((pixmap, reservation)) => {
            return Ok(DecodedAsset {
                pixmap,
                reservation,
                reduction: None,
            });
        }
        Err(rejection) => rejection,
    };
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
    Err(CapabilityDiagnostic {
        code: code.to_owned(),
        node_id: Some(node_id.to_owned()),
        message,
    })
}

/// Size of a PNG that `decode_png_stream` can handle, which excludes interlaced and empty ones.
fn streamable_png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let header = bytes.get(..PNG_HEADER_LEN)?;
    match probe_image_header(header)? {
        (ImageDecodeFormat::Png, w, h) if w > 0 && h > 0 && header[PNG_HEADER_LEN - 1] == 0 => {
            Some((w, h))
        }
        _ => None,
    }
}

/// Whether `decode_image` could reject a streamable PNG for its size.
fn is_png_over_caps(bytes: &[u8]) -> bool {
    streamable_png_size(bytes).is_some_and(|(w, h)| {
        // Only 16-bit colour exceeds RGBA8 natively; RGB counts as RGBA because tRNS adds alpha.
        let is_wide_color = matches!((bytes[24], bytes[25]), (16, 2 | 6));
        let decoded = rgba_bytes(w, h).saturating_mul(if is_wide_color { 2 } else { 1 });
        bytes.len() > MAX_IMAGE_ENCODED_BYTES || decoded > MAX_IMAGE_DECODED_BYTES
    })
}

/// Any read error fails the asset; none may turn into a skipped image.
fn read_asset_stream(
    stream: AssetStream<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<StreamedAsset> {
    let AssetStream {
        byte_len,
        mut reader,
    } = stream;
    let header_len = usize::try_from(byte_len).map_or(PNG_HEADER_LEN, |n| n.min(PNG_HEADER_LEN));
    let mut header = vec![0; header_len];
    reader.read_exact(&mut header).map_err(design_from_io)?;
    let is_png = streamable_png_size(&header).is_some();
    let mut reader = Cursor::new(header).chain(reader);

    if is_png {
        let stream = AssetStream {
            byte_len,
            reader: Box::new(reader),
        };
        return match decode_png_stream(stream, &DesignLimits::default(), budget) {
            Err(DesignError::Validation(message)) => Err(DesignError::Render(message)),
            decoded => decoded.map(StreamedAsset::Png),
        };
    }

    if byte_len > MAX_IMAGE_ENCODED_BYTES as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            actual: byte_len,
            max: MAX_IMAGE_ENCODED_BYTES as u64,
        });
    }
    let reservation = budget.try_reserve(byte_len as usize)?;
    let mut bytes = vec![0; byte_len as usize];
    reader.read_exact(&mut bytes).map_err(design_from_io)?;
    // Checksum errors may surface only when the source reports its end.
    if io::copy(&mut reader.take(1), &mut io::sink()).map_err(design_from_io)? > 0 {
        return Err(DesignError::Render(format!(
            "image asset is longer than its declared {byte_len} bytes"
        )));
    }
    Ok(StreamedAsset::Encoded(bytes, reservation))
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
#[path = "images_tests.rs"]
mod tests;
