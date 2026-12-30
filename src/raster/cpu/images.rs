mod levels;
mod source;

pub(in crate::raster) use source::image_placement;
pub(crate) use source::{ImagePaint, ImageVariant, PlacedImage};

use std::io::{self, Cursor, Read};
use std::sync::Arc;

use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use tiny_skia::{BlendMode as SkiaBlendMode, FilterQuality, Mask, Pixmap, PixmapPaint, Transform};

use crate::assets::png_budget::stream_png_rows;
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
use crate::raster::coverage::Shape;
use crate::raster::display_list::record_icons::icon_usvg_options;
use crate::raster::display_list::{
    DisplayList, InlineImage, PathData, PathFillRule, ResolvedPaint, StopRange, straight_color,
};
use crate::raster::exact::gradient::{GradientShape, GradientTable};
use crate::raster::exact::image_levels::{ImageLevels, Premultiply};
use crate::raster::outline::CanvasTransform;
use crate::raster::paint::PaintImage;
use crate::raster::{
    alloc_budgeted_mask, alloc_budgeted_pixmap, paint, push_diagnostic_dedup_into,
};

use super::CpuTinySkiaBackend;
use levels::{LevelWriter, StraightImage, finished_asset};
#[cfg(test)]
pub(crate) use tests::assets as test_assets;

const CPU_IMAGE_CACHE_CAP_BYTES: usize = 64 * 1024 * 1024;
/// Bytes of a PNG up to and including the interlace method in its IHDR.
const PNG_HEADER_LEN: usize = 29;

/// Two MiB of tables.
const MAX_GRADIENT_TABLES: usize = 256;

#[derive(Clone, Copy)]
pub(super) struct PaintGeometry<'p> {
    pub(super) shape: Shape<'p>,
    /// Whether the shape is a rect with four sharp corners.
    pub(super) is_sharp_rect: bool,
    /// Node-space bounds `[x0, y0, x1, y1]` where a filtered image is cut; `None` when uncut.
    pub(super) cut_bounds: Option<[f32; 4]>,
    /// Where the node of the paint lies, and the same as tiny-skia has it.
    pub(super) place: CanvasTransform,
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

/// The pixels of an image asset and the memory that they are charged for.
#[derive(Debug)]
pub(crate) struct DecodedAsset {
    pub(crate) pixmap: Pixmap,
    pub(crate) reservation: MemoryReservation,
}

/// An asset read to its end; only a PNG can be decoded while it is read.
enum StreamedAsset {
    Level(StraightImage),
    Encoded(Vec<u8>, MemoryReservation),
}

impl CpuTinySkiaBackend<'_> {
    fn touch_decoded_image_lru(&mut self, variant: &ImageVariant) {
        if let Some(pos) = self.decoded_image_lru.iter().position(|k| k == variant) {
            self.decoded_image_lru.remove(pos);
        }
        self.decoded_image_lru.push_back(variant.clone());
    }

    fn evict_images_while(
        &mut self,
        pinned: Option<&ImageVariant>,
        over_limit: impl Fn(&Self) -> bool,
    ) {
        let mut scanned = 0_usize;
        while scanned < self.decoded_image_lru.len() && over_limit(self) {
            let Some(oldest) = self.decoded_image_lru.pop_front() else {
                break;
            };
            if pinned == Some(&oldest) {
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

    pub(super) fn make_room(&mut self, needed_bytes: usize, pinned: Option<&ImageVariant>) {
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
    pub(super) fn decode_image(
        &mut self,
        bytes: &[u8],
    ) -> DesignResult<Result<DecodedImage, ImageRejection>> {
        match self.decode_straight(bytes)? {
            Ok(image) => image.into_premultiplied(Premultiply::Rounded).map(Ok),
            Err(rejection) => Ok(Err(rejection)),
        }
    }

    fn decode_straight(
        &mut self,
        bytes: &[u8],
    ) -> DesignResult<Result<StraightImage, ImageRejection>> {
        let _span = crate::perf::span(crate::perf::Stage::ImageDecode);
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
            let (_, peak_decode_bytes) =
                self.checked_decode_bytes(decode_fmt, (probed_w, probed_h), bytes.len(), 0)?;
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
        let texels = decoded.into_rgba8().into_raw();
        decode_res.resize(decoded_bytes)?;
        drop(encoded_scratch_res);
        Ok(Ok(StraightImage {
            size: [w, h],
            texels,
            reservation: decode_res,
        }))
    }

    /// Makes the texels of `variant` for either backend; a diagnostic means that the asset is missing or not a supported image.
    pub(crate) fn decode_variant(
        &mut self,
        variant: &ImageVariant,
        node_id: &str,
    ) -> DesignResult<Result<DecodedAsset, CapabilityDiagnostic>> {
        let assets = self.assets;
        let ImageVariant {
            asset_hash,
            level,
            filters,
            premultiply,
        } = variant;
        let in_memory = assets.get_asset(asset_hash);
        let decoded = match in_memory.filter(|bytes| !Self::is_streamed(bytes, *level)) {
            Some(bytes) => self.decode_level(bytes, *level)?,
            None => {
                let streamed = self.run_with_eviction_retry(|budget| {
                    let stream = assets.open_asset(asset_hash)?;
                    stream
                        .map(|stream| read_asset_stream(stream, *level, budget))
                        .transpose()
                })?;
                match streamed {
                    None => return Ok(Err(missing_asset(asset_hash, node_id))),
                    Some(StreamedAsset::Level(image)) => Ok(image),
                    Some(StreamedAsset::Encoded(bytes, reservation)) => {
                        // `decode_straight` charges the encoded bytes itself.
                        drop(reservation);
                        self.decode_level(&bytes, *level)?
                    }
                }
            }
        };
        match decoded {
            Ok(image) => finished_asset(image, *filters, *premultiply).map(Ok),
            Err(rejection) => Ok(Err(rejection.diagnostic(asset_hash, node_id))),
        }
    }

    /// Decodes a whole image and halves it as often as `level` says.
    fn decode_level(
        &mut self,
        bytes: &[u8],
        level: u32,
    ) -> DesignResult<Result<StraightImage, ImageRejection>> {
        let full = match self.decode_straight(bytes)? {
            Ok(full) if level > 0 => full,
            decoded => return Ok(decoded),
        };
        let levels = ImageLevels::new(full.size)
            .ok_or_else(|| DesignError::Internal("a decoded image has no pixels".to_owned()))?;
        let mut writer =
            self.run_with_eviction_retry(|budget| LevelWriter::new(levels, level, budget))?;
        for row in full.texels.chunks_exact(full.size[0] as usize * 4) {
            writer.push_row(row)?;
        }
        writer.finish().map(Ok)
    }

    /// Reports an image that cannot be drawn, for strokes that may turn out to have no outline.
    pub(crate) fn report_unusable_image(&mut self, paint: &ResolvedPaint) -> DesignResult<()> {
        match ImagePaint::of(paint) {
            Some(paint) => self.usable_image(&paint).map(|_| ()),
            None => Ok(()),
        }
    }

    #[cfg(any(test, feature = "gpu"))]
    pub(crate) fn take_diagnostics(&mut self) -> Vec<CapabilityDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    /// Returns the transparent-pixel `alpha > 0` mask of `asset_hash`, streaming base PNG rows into a budgeted 1-bit mask; falls back with a diagnostic on memory/size limits.
    pub(crate) fn image_alpha_mask(
        &mut self,
        asset_hash: &str,
        node_id: &str,
    ) -> DesignResult<Option<crate::raster::exact::lattice::ImageAlphaMask>> {
        match self.read_image_alpha_mask(asset_hash, node_id) {
            Ok(mask) => Ok(mask),
            Err(DesignError::LimitExceeded { .. }) => {
                push_diagnostic_dedup_into(
                    &mut self.diagnostics,
                    CapabilityDiagnostic {
                        code: "ShadowContentApproximated".to_owned(),
                        node_id: Some(node_id.to_owned()),
                        message: format!(
                            "effect drop shadow on image `{asset_hash}` is cast by its whole outline because its alpha mask exceeded the memory or size limit"
                        ),
                    },
                );
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn read_image_alpha_mask(
        &mut self,
        asset_hash: &str,
        node_id: &str,
    ) -> DesignResult<Option<crate::raster::exact::lattice::ImageAlphaMask>> {
        let variant = ImageVariant::full(asset_hash);
        if self.decoded_images.contains_key(&variant) {
            self.touch_decoded_image_lru(&variant);
            let build = |this: &Self| {
                let Some(decoded) = this.decoded_images.get(&variant) else {
                    return Ok(None);
                };
                let size = [decoded.pixmap.width(), decoded.pixmap.height()];
                crate::raster::exact::lattice::ImageAlphaMask::from_rgba(
                    size,
                    decoded.pixmap.data(),
                    &this.budget,
                )
            };
            return match build(self) {
                Err(DesignError::LimitExceeded { .. }) => {
                    self.make_room(usize::MAX, Some(&variant));
                    build(self)
                }
                other => other,
            };
        }
        let assets = self.assets;
        if let Some(bytes) = assets.get_asset(asset_hash) {
            if streamable_png_size(bytes).is_some() {
                let found = self.run_with_eviction_retry(|budget| {
                    levels::stream_png_alpha_mask(AssetStream::from_slice(bytes), budget)
                })?;
                if let Some(mask) = found {
                    return Ok(mask);
                }
            }
        } else {
            let found = self.run_with_eviction_retry(|budget| {
                let Some(stream) = assets.open_asset(asset_hash)? else {
                    return Ok(None);
                };
                levels::stream_png_alpha_mask(stream, budget)
            })?;
            if let Some(mask) = found {
                return Ok(mask);
            }
        }
        let Ok(decoded) = self.decode_variant(&variant, node_id)? else {
            return Ok(None);
        };
        let size = [decoded.pixmap.width(), decoded.pixmap.height()];
        let data = decoded.pixmap.data();
        match crate::raster::exact::lattice::ImageAlphaMask::from_rgba(size, data, &self.budget) {
            Err(DesignError::LimitExceeded { .. }) => {
                self.make_room(usize::MAX, None);
                crate::raster::exact::lattice::ImageAlphaMask::from_rgba(size, data, &self.budget)
            }
            other => other,
        }
    }

    /// False after a diagnostic when the image cannot be decoded.
    fn ensure_image_decoded(
        &mut self,
        variant: &ImageVariant,
        size: [u32; 2],
        node_id: &str,
    ) -> DesignResult<bool> {
        if !self.decoded_images.contains_key(variant) {
            self.make_image_cache_room(rgba_bytes(size[0], size[1]));
            match self.decode_variant(variant, node_id)? {
                Ok(decoded) => {
                    self.decoded_images_total_bytes = self
                        .decoded_images_total_bytes
                        .saturating_add(decoded.reservation.bytes());
                    self.decoded_images.insert(variant.clone(), decoded);
                }
                Err(diagnostic) => {
                    push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
                    return Ok(false);
                }
            }
        }
        self.touch_decoded_image_lru(variant);
        Ok(true)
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
        if let ResolvedPaint::Pattern { cell, start } = paint {
            return self.fill_pattern(target, clip, geom, (cell, *start), (blend_mode, opacity));
        }
        let ir_paint = Paint {
            visible: true,
            opacity,
            blend_mode,
            kind: resolved_paint_kind(dl, paint)?,
        };
        let image_paint = ImagePaint::of(paint);
        let node_id = image_paint.map_or("", |image| image.node_id);
        let mut placed = None;
        if let Some(image) = &image_paint {
            let place = geom.place;
            placed = self.place_image(image, place.to_canvas(), geom.node_size, [0; 2])?;
            if let Some(placed) = &mut placed {
                placed.space = placed.space.seen_from(place.origin());
                if let Some(bounds) = geom.cut_bounds
                    && let Some(kernel) = &mut placed.space.cubic
                {
                    kernel.cut_to_bounds(place.to_canvas(), bounds);
                }
            }
        }
        if let Some(PlacedImage { variant, space }) = &placed
            && !self.ensure_image_decoded(variant, space.size, node_id)?
        {
            placed = None;
        }
        let table = self.gradient_table(&ir_paint.kind)?;
        let image = placed.as_ref().and_then(|PlacedImage { variant, space }| {
            let decoded = self.decoded_images.get(variant)?;
            Some(PaintImage::Placed(&decoded.pixmap, space))
        });
        if matches!(ir_paint.kind, PaintKind::Video { .. }) && image.is_none() {
            let message = "video paint has no decodable poster; skipped".to_owned();
            self.push_diag("UnsupportedPaintDiagnostic", Some(node_id), message);
            return Ok(());
        }
        let mut fill_target = paint::FillTarget {
            pixmap: target,
            shape: geom.shape,
            passes: self.passes,
            is_sharp_rect: geom.is_sharp_rect,
            place: geom.place,
            transform: geom.transform,
            node_size: geom.node_size,
            clip_mask: clip,
            rows: geom.rows,
            gradient: table.as_deref(),
            rounding: self.rounding,
            dither: self.look.dither,
        };
        if let Some(color) = paint::solid_bytes(paint, opacity.min(1.0)) {
            return fill_target.fill_solid(blend_mode, color);
        }
        paint::paint_fill(
            &mut fill_target,
            &ir_paint,
            node_id,
            image,
            &mut self.diagnostics,
        )
    }

    /// The colour table of a gradient, kept for later bands and draws.
    fn gradient_table(&mut self, kind: &PaintKind) -> DesignResult<Option<Arc<GradientTable>>> {
        let (shape, stops) = match kind {
            PaintKind::GradientLinear { stops, .. } => (GradientShape::Linear, stops),
            PaintKind::GradientRadial { stops, .. } => (GradientShape::Radial, stops),
            PaintKind::GradientAngular { stops, .. } => (GradientShape::Angular, stops),
            PaintKind::GradientDiamond { stops, .. } => (GradientShape::Diamond, stops),
            _ => return Ok(None),
        };
        let colors = || stops.iter().map(|stop| (stop.position, stop.color));
        let key = GradientTable::key(shape, colors());
        if let Some((table, _)) = self.gradient_tables.get(&key) {
            return Ok(Some(Arc::clone(table)));
        }
        if self.gradient_tables.len() >= MAX_GRADIENT_TABLES {
            self.gradient_tables.clear();
        }
        let mut charge = self.try_reserve_evicting(GradientTable::build_bytes(stops.len()))?;
        let Some(table) = GradientTable::new(shape, colors()).map(Arc::new) else {
            return Ok(None);
        };
        charge.resize(GradientTable::STORAGE_BYTES)?;
        self.gradient_tables
            .insert(key, (Arc::clone(&table), charge));
        Ok(Some(table))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_svg_icon(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        tinted_svg: &str,
        transform: Transform,
        svg_size: [f32; 2],
        node_size: [f32; 2],
        visible: bool,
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
        let _op = visible.then(|| crate::perf::op(crate::perf::PaintOp::Fill));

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
        (place, transform): (CanvasTransform, Transform),
        node_size: [f32; 2],
        blend_mode: BlendMode,
        opacity: f32,
        visible: bool,
    ) -> DesignResult<()> {
        let [node_w, node_h] = node_size;
        let invertible = transform.invert().is_some_and(|ts| ts.is_finite());
        if opacity <= 0.0 || node_w <= 0.0 || node_h <= 0.0 || !invertible {
            return Ok(());
        }
        let _op = visible.then(|| crate::perf::op(crate::perf::PaintOp::Image));
        let (mut pixmap, _res) = self.alloc_pixmap_evicting(image.width(), image.height())?;
        pixmap.data_mut().copy_from_slice(image.rgba());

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
                rotation: 0.0,
            },
        };
        let area = PathData::rect([0.0, 0.0, node_w, node_h]);
        let mut fill_target = paint::FillTarget {
            pixmap: target,
            shape: Shape {
                outline: (&area).into(),
                fill_rule: PathFillRule::NonZero,
                place,
            },
            passes: self.passes,
            is_sharp_rect: false,
            place,
            transform,
            node_size,
            clip_mask: clip,
            rows: None,
            gradient: None,
            rounding: self.rounding,
            dither: self.look.dither,
        };
        paint::paint_fill(
            &mut fill_target,
            &ir_paint,
            "",
            Some(PaintImage::Inline(&pixmap)),
            &mut self.diagnostics,
        )
    }
}

fn missing_asset(asset_hash: &str, node_id: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "MissingImageAsset".to_owned(),
        node_id: Some(node_id.to_owned()),
        message: format!("missing image asset `{asset_hash}` in asset store"),
    }
}

fn encoded_limit(byte_len: u64) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_IMAGE_ENCODED_BYTES",
        actual: byte_len,
        max: MAX_IMAGE_ENCODED_BYTES as u64,
    }
}

impl ImageRejection {
    fn diagnostic(self, asset_hash: &str, node_id: &str) -> CapabilityDiagnostic {
        let (code, message) = match self {
            Self::UnsupportedFormat(f) => (
                "UnsupportedImageFormat",
                format!("unsupported image format `{f:?}` for asset `{asset_hash}`"),
            ),
            Self::UnrecognizedFormat => (
                "UnsupportedImageFormat",
                format!("unrecognized image format for asset `{asset_hash}`"),
            ),
            Self::ZeroDimensions => (
                "MissingImageAsset",
                format!("image asset `{asset_hash}` has zero dimensions (0x0)"),
            ),
        };
        CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: Some(node_id.to_owned()),
            message,
        }
    }
}

/// Size of a PNG that `stream_png_rows` can handle, which excludes interlaced and empty ones.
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
    level: u32,
    budget: &RequestMemoryBudget,
) -> DesignResult<StreamedAsset> {
    let AssetStream {
        byte_len,
        mut reader,
    } = stream;
    let header_len = usize::try_from(byte_len).map_or(PNG_HEADER_LEN, |n| n.min(PNG_HEADER_LEN));
    let mut header = vec![0; header_len];
    reader.read_exact(&mut header).map_err(design_from_io)?;
    let png_size = streamable_png_size(&header);
    let mut reader = Cursor::new(header).chain(reader);

    if let Some(levels) = png_size.and_then(|(w, h)| ImageLevels::new([w, h])) {
        let _span = crate::perf::span(crate::perf::Stage::ImageDecode);
        let stream = AssetStream {
            byte_len,
            reader: Box::new(reader),
        };
        let mut writer = LevelWriter::new(levels, level, budget)?;
        let mut push = |row: &[u8]| writer.push_row(row);
        return match stream_png_rows(stream, &DesignLimits::default(), budget, &mut push) {
            Err(DesignError::Validation(message)) => Err(DesignError::Render(message)),
            Err(error) => Err(error),
            Ok(()) => writer.finish().map(StreamedAsset::Level),
        };
    }

    if byte_len > MAX_IMAGE_ENCODED_BYTES as u64 {
        return Err(encoded_limit(byte_len));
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
        ResolvedPaint::Constant(color) => PaintKind::Solid {
            color: straight_color(*color),
            token_ref: None,
        },
        ResolvedPaint::LinearGradient { stops, transform } => PaintKind::GradientLinear {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
            interpolation: Default::default(),
        },
        ResolvedPaint::RadialGradient { stops, transform } => PaintKind::GradientRadial {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
            interpolation: Default::default(),
        },
        ResolvedPaint::AngularGradient { stops, transform } => PaintKind::GradientAngular {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
            interpolation: Default::default(),
        },
        ResolvedPaint::DiamondGradient { stops, transform } => PaintKind::GradientDiamond {
            stops: resolved_stops(dl, *stops)?,
            transform: *transform,
            interpolation: Default::default(),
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
            turns,
            filters,
            ..
        } => PaintKind::Image {
            asset_hash: asset_hash.clone(),
            scale_mode: *scale_mode,
            image_transform: *image_transform,
            scaling_factor: *scaling_factor,
            filters: *filters,
            rotation: turns.degrees(),
        },
        ResolvedPaint::Pattern { .. } => {
            return Err(DesignError::Internal(
                "a pattern is filled from its picture".to_owned(),
            ));
        }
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
