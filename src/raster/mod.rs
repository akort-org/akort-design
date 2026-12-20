pub mod paint;
pub mod pixel_diff;
pub mod svg_export;

pub use crate::limits::{MemoryReservation, RequestMemoryBudget};
pub use pixel_diff::{
    DefaultPixelComparator, DiffBounds, diff_rgba_with_bounds, diff_rgba_with_bounds_precharged,
    diff_rgba_with_budget,
};
pub use svg_export::{SvgExportOutput, export_svg, export_svg_with_assets, export_svg_with_budget};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::fmt::Write as _;
use std::io::{Cursor, Write as _};

use base64::Engine as _;
use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    instance::Size as SkrifaSize,
    outline::{DrawSettings, OutlinePen},
};
use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use sha2::{Digest, Sha256};
use svgtypes::{PathParser, PathSegment as SvgPathSegment};
use tiny_skia::{
    BlendMode as SkiaBlendMode, ColorU8, FillRule, FilterQuality, IntRect, IntSize, Mask, MaskType,
    Paint as SkiaPaint, Path, PathBuilder, PathSegment, Pixmap, PixmapPaint, Point,
    PremultipliedColorU8, Rect, Shader, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii,
    EffectKind, EllipseArc, FontFaceData, LayoutBox, MaskKind, NodeId, NodeKind, NodeRecord,
    OccurrenceId, PageMeta, Paint, PaintKind, PositionedGlyph, PreparedRenderData, ResolvedView,
    RgbaImage, ShapedGlyphRun, ShapedText, Stroke, StrokeAlign, TextData, TextDecoration,
    TextStyle, Transform2D,
};
use crate::layout::{
    ResolvedOccurrence, build_local_transform2d, compose_transform2d,
    compute_transformed_render_bounds, resolve_occurrence, resolve_root_occurrence,
    transformed_rect_aabb,
};
use crate::limits::{
    ImageDecodeFormat, MAX_AST_DEPTH, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MAX_POLYGON_SIDES,
    MAX_RENDER_EDGE, MAX_RENDER_PIXELS, estimate_image_decode_scratch_bytes,
    estimate_image_decode_total_bytes,
};
use crate::traits::{AssetLookup, IconResolver, TextShaper};

pub const MAX_SURFACE_BYTES: usize = (MAX_RENDER_PIXELS as usize) * 4;
pub const MAX_DECODED_IMAGE_BUFFER_BYTES: usize = MAX_IMAGE_DECODED_BYTES;

pub(crate) fn alloc_budgeted_pixmap(
    budget: &RequestMemoryBudget,
    width: u32,
    height: u32,
) -> DesignResult<(Pixmap, MemoryReservation)> {
    if width == 0 || height == 0 {
        return Err(DesignError::InvalidParams(
            "render surface dimensions must be non-zero".to_owned(),
        ));
    }
    if width > MAX_RENDER_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(width),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    if height > MAX_RENDER_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(height),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_RENDER_PIXELS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_PIXELS",
            actual: pixels,
            max: MAX_RENDER_PIXELS,
        });
    }
    let bytes = usize::try_from(pixels.saturating_mul(4)).unwrap_or(usize::MAX);
    if bytes > MAX_SURFACE_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SURFACE_BYTES",
            actual: bytes as u64,
            max: MAX_SURFACE_BYTES as u64,
        });
    }
    let reservation = budget.try_reserve(bytes)?;
    let pixmap = Pixmap::new(width, height).ok_or_else(|| {
        DesignError::Render(format!("failed to allocate {width}x{height} pixmap"))
    })?;
    Ok((pixmap, reservation))
}

pub(crate) fn alloc_budgeted_mask(
    budget: &RequestMemoryBudget,
    width: u32,
    height: u32,
) -> DesignResult<(Mask, MemoryReservation)> {
    if width == 0 || height == 0 {
        return Err(DesignError::InvalidParams(
            "mask dimensions must be non-zero".to_owned(),
        ));
    }
    if width > MAX_RENDER_EDGE || height > MAX_RENDER_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(width.max(height)),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_RENDER_PIXELS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_PIXELS",
            actual: pixels,
            max: MAX_RENDER_PIXELS,
        });
    }
    let bytes = usize::try_from(pixels).unwrap_or(usize::MAX);
    let reservation = budget.try_reserve(bytes)?;
    let mask = Mask::new(width, height)
        .ok_or_else(|| DesignError::Render(format!("failed to allocate {width}x{height} mask")))?;
    Ok((mask, reservation))
}

struct BudgetedVecWriter<'a> {
    budget: &'a RequestMemoryBudget,
    buf: Vec<u8>,
    res: MemoryReservation,
    error: Option<DesignError>,
}

impl<'a> BudgetedVecWriter<'a> {
    fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        let res = budget.try_reserve(0)?;
        Ok(Self {
            budget,
            buf: Vec::new(),
            res,
            error: None,
        })
    }

    fn take_error(&mut self) -> Option<DesignError> {
        self.error.take()
    }
}

impl std::io::Write for BudgetedVecWriter<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.error.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "request memory budget exceeded",
            ));
        }
        if data.is_empty() {
            return Ok(0);
        }
        let Some(needed) = self.buf.len().checked_add(data.len()) else {
            self.error = Some(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            });
            return Err(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "PNG output length overflow",
            ));
        };
        let old_cap = self.buf.capacity();
        if needed > old_cap {
            let _copy_overlap = if old_cap > 0 {
                match self.budget.try_reserve(old_cap) {
                    Ok(r) => Some(r),
                    Err(err) => {
                        self.error = Some(err);
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::OutOfMemory,
                            "request memory budget exceeded",
                        ));
                    }
                }
            } else {
                None
            };
            let grown = needed.max(old_cap.saturating_mul(2)).max(4096);
            let target_cap = if self.res.resize(grown).is_ok() {
                grown
            } else {
                match self.res.resize(needed) {
                    Ok(()) => needed,
                    Err(err) => {
                        self.error = Some(err);
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::OutOfMemory,
                            "request memory budget exceeded",
                        ));
                    }
                }
            };
            self.buf.reserve_exact(target_cap - self.buf.len());
            if self.buf.capacity() != self.res.bytes()
                && let Err(err) = self.res.resize(self.buf.capacity())
            {
                self.error = Some(err);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "request memory budget exceeded",
                ));
            }
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn encode_rgba_png_deterministic(rgba: &RgbaImage) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    let (bytes, _res) = encode_rgba_png_deterministic_budgeted(rgba, &budget)?;
    Ok(bytes)
}

pub fn encode_rgba_png_deterministic_budgeted(
    rgba: &RgbaImage,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    const STREAM_CHUNK: usize = 32 * 1024;
    const FLATE2_WRITER_BUF_BYTES: usize = 32 * 1024;
    const PNG_COMPRESSOR_SCRATCH_BYTES: usize = 512 * 1024;
    if rgba.width == 0 || rgba.height == 0 {
        return Err(DesignError::InvalidParams(
            "cannot encode empty RGBA image".to_owned(),
        ));
    }
    let expected = (rgba.width as usize)
        .checked_mul(rgba.height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| DesignError::InvalidParams("RGBA image size overflow".to_owned()))?;
    if rgba.pixels.len() != expected {
        return Err(DesignError::InvalidParams(format!(
            "RGBA pixel buffer length {} != expected {expected}",
            rgba.pixels.len()
        )));
    }
    let row_bytes = (rgba.width as usize).saturating_mul(4);
    let scratch_bytes = row_bytes
        .saturating_mul(3)
        .saturating_add(STREAM_CHUNK)
        .saturating_add(FLATE2_WRITER_BUF_BYTES)
        .saturating_add(PNG_COMPRESSOR_SCRATCH_BYTES);
    let scratch_res = budget.try_reserve(scratch_bytes)?;
    let mut sink = BudgetedVecWriter::new(budget)?;
    let encode_res: Result<(), png::EncodingError> = (|| {
        let mut encoder = png::Encoder::new(&mut sink, rgba.width, rgba.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Balanced);
        encoder.set_filter(png::Filter::Paeth);
        let mut writer = encoder.write_header()?;
        {
            let mut stream = writer.stream_writer_with_size(STREAM_CHUNK)?;
            stream.write_all(&rgba.pixels)?;
            stream.finish()?;
        }
        writer.finish()?;
        Ok(())
    })();
    if let Some(err) = sink.take_error() {
        return Err(err);
    }
    if let Err(err) = encode_res {
        return Err(DesignError::Render(format!("png encoding failed: {err}")));
    }
    drop(scratch_res);
    Ok((sink.buf, sink.res))
}

#[derive(Debug, Clone)]
pub struct RasterOptions {
    pub scale: f32,
    pub max_edge: Option<u32>,
    pub background: Option<ColorRgba>,
    pub budget: RequestMemoryBudget,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            scale: 1.0,
            max_edge: None,
            background: None,
            budget: RequestMemoryBudget::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RasterOutput {
    pub image: RgbaImage,
    pub png_bytes: Vec<u8>,
    pub png_sha256: String,
    pub scale_applied: f32,
    pub diagnostics: Vec<CapabilityDiagnostic>,
    pub budget_guard: crate::limits::ReservationHandle,
}

#[derive(Debug)]
pub struct ArtboardRender {
    node_id: NodeId,
    output: RasterOutput,
}

impl ArtboardRender {
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    pub fn output(&self) -> &RasterOutput {
        &self.output
    }

    pub(crate) fn into_parts(self) -> (NodeId, RasterOutput) {
        (self.node_id, self.output)
    }
}

pub struct Rasterizer<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    assets: &'a dyn AssetLookup,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
    prepared: Option<&'a PreparedRenderData>,
    cosmic_shaper: Option<&'a crate::text_icons::CosmicTextShaper>,
}

impl<'a> Rasterizer<'a> {
    pub fn new(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        assets: &'a dyn AssetLookup,
        shaper: &'a dyn TextShaper,
        icons: &'a dyn IconResolver,
    ) -> Self {
        Self {
            doc,
            resolved,
            assets,
            shaper,
            icons,
            prepared: None,
            cosmic_shaper: None,
        }
    }

    pub fn new_with_cosmic_shaper(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        assets: &'a dyn AssetLookup,
        shaper: &'a crate::text_icons::CosmicTextShaper,
        icons: &'a dyn IconResolver,
    ) -> Self {
        Self {
            doc,
            resolved,
            assets,
            shaper,
            icons,
            prepared: None,
            cosmic_shaper: Some(shaper),
        }
    }

    pub fn with_prepared(mut self, prepared: &'a PreparedRenderData) -> Self {
        self.prepared = Some(prepared);
        self
    }

    pub fn with_cosmic_shaper(mut self, shaper: &'a crate::text_icons::CosmicTextShaper) -> Self {
        self.cosmic_shaper = Some(shaper);
        self
    }

    pub fn render_node(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        if let Some(page) = self.doc.pages.iter().find(|p| &p.id == node_id) {
            return self.render_page_inner(page, opts);
        }

        let target = resolve_standalone_target(self.doc, self.resolved, node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
        let (crop_x, crop_y, crop_w, crop_h) = target.crop_bounds;
        let (px_w, px_h, scale) = compute_surface_size(crop_w.max(1.0), crop_h.max(1.0), opts)?;

        let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;
        if let Some(bg) = opts.background {
            canvas.fill(paint::color_to_skia(bg, 1.0));
        }

        let viewport_ts = Transform::from_scale(scale, scale).pre_translate(-crop_x, -crop_y);
        let mut session = RenderSession::new(self, opts.budget.clone(), scale, viewport_ts);
        let override_world_ts = viewport_ts.pre_concat(transform2d_to_skia(target.root_world_ts));
        session.render_occurrence(
            &mut canvas,
            &target.occ.occ_id,
            &target.occ.source_id,
            viewport_ts,
            target.parent_origin,
            Some(override_world_ts),
            None,
        )?;
        let diagnostics = std::mem::take(&mut session.diagnostics);
        drop(session);

        finalize_raster_output(canvas, canvas_res, scale, diagnostics, &opts.budget)
    }

    pub fn render_page(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        let page = self
            .doc
            .pages
            .iter()
            .find(|p| &p.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;
        self.render_page_inner(page, opts)
    }

    pub fn render_artboards_streaming<F>(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
        mut on_artboard: F,
    ) -> DesignResult<()>
    where
        F: FnMut(ArtboardRender) -> DesignResult<()>,
    {
        let page = self
            .doc
            .pages
            .iter()
            .find(|p| &p.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;
        for child_id in &page.root_children {
            let output = self.render_node(child_id, opts)?;
            on_artboard(ArtboardRender {
                node_id: child_id.clone(),
                output,
            })?;
        }
        Ok(())
    }

    pub fn render_artboards(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<Vec<(NodeId, RasterOutput)>> {
        let mut results = Vec::new();
        self.render_artboards_streaming(page_id, opts, |artboard| {
            results.push(artboard.into_parts());
            Ok(())
        })?;
        Ok(results)
    }

    fn render_page_inner(
        &self,
        page: &PageMeta,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        let (crop_x, crop_y, base_w, base_h) =
            compute_page_crop_bounds(self.doc, self.resolved, page);
        let (px_w, px_h, scale) = compute_surface_size(base_w.max(1.0), base_h.max(1.0), opts)?;
        let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;
        if let Some(bg) = opts.background.or(page.background) {
            canvas.fill(paint::color_to_skia(bg, 1.0));
        }

        let ordered: Vec<(OccurrenceId, NodeId)> = page
            .root_children
            .iter()
            .filter_map(|child_id| {
                resolve_root_occurrence(self.doc, self.resolved, child_id)
                    .map(|occ| (occ.occ_id, occ.source_id))
            })
            .collect();

        let viewport_ts = Transform::from_scale(scale, scale).pre_translate(-crop_x, -crop_y);
        let mut session = RenderSession::new(self, opts.budget.clone(), scale, viewport_ts);
        session.render_children_with_masks(&mut canvas, &ordered, viewport_ts, None, None)?;
        let diagnostics = std::mem::take(&mut session.diagnostics);
        drop(session);

        finalize_raster_output(canvas, canvas_res, scale, diagnostics, &opts.budget)
    }
}

fn compute_surface_size(
    base_w: f32,
    base_h: f32,
    opts: &RasterOptions,
) -> DesignResult<(u32, u32, f32)> {
    if !opts.scale.is_finite() || opts.scale <= 0.0 {
        return Err(DesignError::InvalidParams(format!(
            "invalid raster scale {}: expected finite positive number",
            opts.scale
        )));
    }
    let mut scale = opts.scale;
    if let Some(max_edge) = opts.max_edge
        && max_edge > 0
    {
        let raw_max = (base_w * scale).max(base_h * scale);
        if raw_max > max_edge as f32 {
            scale *= (max_edge as f32) / raw_max;
        }
    }
    let px_w = (base_w * scale).round().max(1.0) as u32;
    let px_h = (base_h * scale).round().max(1.0) as u32;
    Ok((px_w, px_h, scale))
}

fn finalize_raster_output(
    canvas: Pixmap,
    canvas_res: MemoryReservation,
    scale_applied: f32,
    diagnostics: Vec<CapabilityDiagnostic>,
    budget: &RequestMemoryBudget,
) -> DesignResult<RasterOutput> {
    let width = canvas.width();
    let height = canvas.height();
    let pixels = canvas.take_demultiplied();
    let image = RgbaImage {
        width,
        height,
        pixels,
        budget_guard: crate::limits::ReservationHandle::from_reservation(canvas_res),
    };
    let (png_bytes, png_res) = encode_rgba_png_deterministic_budgeted(&image, budget)?;
    let png_sha256 = hex::encode(Sha256::digest(&png_bytes));
    Ok(RasterOutput {
        image,
        png_bytes,
        png_sha256,
        scale_applied,
        diagnostics,
        budget_guard: crate::limits::ReservationHandle::from_reservation(png_res),
    })
}

struct RenderSession<'a> {
    rasterizer: &'a Rasterizer<'a>,
    budget: RequestMemoryBudget,
    scale: f32,
    viewport_ts: Transform,
    retained_fonts: BTreeMap<String, (FontFaceData, MemoryReservation)>,
    prepared_font_reservations: BTreeMap<String, MemoryReservation>,
    decoded_images: BTreeMap<String, (Pixmap, MemoryReservation)>,
    decoded_image_lru: VecDeque<String>,
    decoded_images_total_bytes: usize,
    diagnostics: Vec<CapabilityDiagnostic>,
}

impl<'a> RenderSession<'a> {
    fn new(
        rasterizer: &'a Rasterizer<'a>,
        budget: RequestMemoryBudget,
        scale: f32,
        viewport_ts: Transform,
    ) -> Self {
        Self {
            rasterizer,
            budget,
            scale,
            viewport_ts,
            retained_fonts: BTreeMap::new(),
            prepared_font_reservations: BTreeMap::new(),
            decoded_images: BTreeMap::new(),
            decoded_image_lru: VecDeque::new(),
            decoded_images_total_bytes: 0,
            diagnostics: Vec::new(),
        }
    }

    fn touch_decoded_image_lru(&mut self, asset_hash: &str) {
        if let Some(pos) = self.decoded_image_lru.iter().position(|k| k == asset_hash) {
            self.decoded_image_lru.remove(pos);
        }
        self.decoded_image_lru.push_back(asset_hash.to_owned());
    }

    fn evict_decoded_images_until(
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

    fn try_reserve_evicting(&mut self, bytes: usize) -> DesignResult<MemoryReservation> {
        if self.budget.remaining_bytes() < bytes {
            self.evict_decoded_images_until(bytes, None, None);
        }
        self.budget.try_reserve(bytes)
    }

    fn alloc_pixmap_evicting(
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

    fn alloc_mask_evicting(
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

    fn run_with_image_eviction_retry<T>(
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

    fn ensure_font_retained(&mut self, face_id: &str) -> DesignResult<bool> {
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

    fn ensure_image_decoded(&mut self, asset_hash: &str, node_id: &str) -> DesignResult<()> {
        if self.decoded_images.contains_key(asset_hash) {
            self.touch_decoded_image_lru(asset_hash);
            return Ok(());
        }
        let Some(bytes) = self.rasterizer.assets.get_asset(asset_hash) else {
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

    #[allow(clippy::too_many_arguments)]
    fn dispatch_paint_fill(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        fill_rule: FillRule,
        transform: Transform,
        node_w: f32,
        node_h: f32,
        clip_mask: Option<&Mask>,
        paint: &Paint,
        node_id: &str,
    ) -> DesignResult<()> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(());
        }
        let asset_hash = paint_image_asset_hash(paint);
        if let Some(hash) = asset_hash {
            self.ensure_image_decoded(hash, node_id)?;
        }
        let needed_scratch = match &paint.kind {
            PaintKind::Image {
                scale_mode,
                filters,
                ..
            } => {
                let img_bytes = asset_hash
                    .and_then(|h| self.decoded_images.get(h))
                    .map_or(0, |(_, r)| r.bytes());
                let filter_bytes = if filters.is_some() { img_bytes } else { 0 };
                let fit_bytes = if *scale_mode == crate::ir::ImageScaleMode::Fit {
                    (target.width() as usize).saturating_mul(target.height() as usize)
                } else {
                    0
                };
                filter_bytes.saturating_add(fit_bytes)
            }
            PaintKind::GradientAngular { .. } | PaintKind::GradientDiamond { .. } => {
                (target.width() as usize)
                    .saturating_mul(target.height() as usize)
                    .saturating_mul(5)
            }
            _ if paint::is_custom_blend_mode(paint.blend_mode) => target.data().len(),
            _ => 0,
        };
        if needed_scratch > 0 && self.budget.remaining_bytes() < needed_scratch {
            self.evict_decoded_images_until(needed_scratch, None, asset_hash);
        }
        let img_ref = asset_hash.and_then(|h| self.decoded_images.get(h).map(|(p, _)| p));
        if matches!(paint.kind, PaintKind::Video { .. }) && img_ref.is_none() {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: "video paint has no decodable poster; skipped".to_owned(),
            });
            return Ok(());
        }
        let mut fill_target = paint::FillTarget {
            pixmap: target,
            path,
            fill_rule,
            transform,
            node_w,
            node_h,
            clip_mask,
            budget: &self.budget,
        };
        paint::paint_fill(
            &mut fill_target,
            paint,
            node_id,
            img_ref,
            &mut self.diagnostics,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_paint_stroke(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        fill_rule: FillRule,
        transform: Transform,
        node_w: f32,
        node_h: f32,
        clip_mask: Option<&Mask>,
        node: &NodeRecord,
        stroke: &Stroke,
    ) -> DesignResult<()> {
        if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
            return Ok(());
        }
        let has_per_side = node.stroke_weights.is_some_and(|sw| {
            let eps = 1e-4;
            (sw.top - stroke.weight).abs() > eps
                || (sw.right - stroke.weight).abs() > eps
                || (sw.bottom - stroke.weight).abs() > eps
                || (sw.left - stroke.weight).abs() > eps
        });
        if stroke.weight <= 0.0 && !has_per_side {
            emit_unsupported_paint_diagnostic(
                &stroke.paint,
                node.id.as_str(),
                false,
                &mut self.diagnostics,
            );
            return Ok(());
        }
        let asset_hash = paint_image_asset_hash(&stroke.paint);
        if let Some(hash) = asset_hash {
            self.ensure_image_decoded(hash, node.id.as_str())?;
        }
        let mask_scratch = (target.width() as usize).saturating_mul(target.height() as usize);
        if self.budget.remaining_bytes() < mask_scratch {
            self.evict_decoded_images_until(mask_scratch, None, asset_hash);
        }
        let img_ref = asset_hash.and_then(|h| self.decoded_images.get(h).map(|(p, _)| p));
        if matches!(stroke.paint.kind, PaintKind::Video { .. }) && img_ref.is_none() {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedPaintDiagnostic".to_owned(),
                node_id: Some(node.id.as_str().to_owned()),
                message: "video paint has no decodable poster; skipped".to_owned(),
            });
            return Ok(());
        }
        let mut stroke_target = paint::FillTarget {
            pixmap: target,
            path,
            fill_rule,
            transform,
            node_w,
            node_h,
            clip_mask,
            budget: &self.budget,
        };
        paint::paint_single_stroke(
            &mut stroke_target,
            node,
            stroke,
            img_ref,
            &mut self.diagnostics,
        )
    }

    fn is_saved_text_glyphs_valid(
        &self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
    ) -> bool {
        if let Some(prepared) = self.rasterizer.prepared {
            if prepared.invalidated_nodes.contains(&node.id)
                || prepared.invalidated_nodes.contains(source_id)
                || prepared
                    .invalidated_nodes
                    .contains(&NodeId::new(occ_id.as_str()))
            {
                return false;
            }
            if let Some(src_id) = &node.source_id
                && prepared
                    .invalidated_nodes
                    .contains(&NodeId::new(src_id.as_str()))
            {
                return false;
            }
        }
        let direct_occ = OccurrenceId::new(node.id.as_str());
        let source_occ = node.source_id.as_ref().map(OccurrenceId::from_source);
        !has_text_altering_binding(
            self.rasterizer.resolved,
            occ_id,
            source_id,
            node,
            &direct_occ,
            source_occ.as_ref(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_occurrence_canvas_transform(
        &self,
        occ_id: &OccurrenceId,
        node: &NodeRecord,
        parent_ts: Transform,
        parent_origin: Option<(f32, f32)>,
        override_world_ts: Option<Transform>,
        abs_x: f32,
        abs_y: f32,
        w: f32,
        h: f32,
    ) -> Transform {
        if let Some(forced) = override_world_ts {
            return forced;
        }
        if let Some(&stored_wt) = self.rasterizer.resolved.world_transforms.get(occ_id) {
            return self.viewport_ts.pre_concat(transform2d_to_skia(stored_wt));
        }
        let has_layout_box = lookup_layout_box(self.rasterizer.resolved, occ_id, node).is_some();
        let (local_x, local_y) = if let Some((px, py)) = parent_origin {
            if has_layout_box
                && let Some(parent_world_ts) = self
                    .viewport_ts
                    .invert()
                    .map(|inv_vp| inv_vp.pre_concat(parent_ts))
                && let Some(inv_parent_world) = parent_world_ts.invert()
            {
                let mut pt = Point::from_xy(abs_x, abs_y);
                inv_parent_world.map_point(&mut pt);
                if pt.x.is_finite() && pt.y.is_finite() {
                    (pt.x, pt.y)
                } else {
                    (abs_x - px, abs_y - py)
                }
            } else {
                (abs_x - px, abs_y - py)
            }
        } else {
            (abs_x, abs_y)
        };
        let node_local_ts = build_node_local_transform(local_x, local_y, w, h, node);
        parent_ts.pre_concat(node_local_ts)
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_pass_through_roi(
        &self,
        occ: &ResolvedOccurrence<'_>,
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        cw: u32,
        ch: u32,
        layer_blur_radius: Option<f32>,
    ) -> Option<(i32, i32, u32, u32)> {
        if cw == 0 || ch == 0 {
            return None;
        }
        let Some(inv_vp) = self.viewport_ts.invert() else {
            return Some((0, 0, cw, ch));
        };
        let mut check_visited = BTreeSet::new();
        if subtree_has_unbounded_ink(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ,
            &mut check_visited,
        ) {
            return Some((0, 0, cw, ch));
        }
        let node_world_ts_2d = skia_to_transform2d(inv_vp.pre_concat(world_ts));
        let (bx, by, bw, bh) = compute_crop_bounds_from_world_ts(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ,
            node_world_ts_2d,
            abs_origin,
            w,
            h,
        );
        if !bx.is_finite() || !by.is_finite() || !bw.is_finite() || !bh.is_finite() {
            return Some((0, 0, cw, ch));
        }
        let corners = [
            Point::from_xy(bx, by),
            Point::from_xy(bx + bw, by),
            Point::from_xy(bx + bw, by + bh),
            Point::from_xy(bx, by + bh),
        ];
        let mut c_min_x = f32::INFINITY;
        let mut c_min_y = f32::INFINITY;
        let mut c_max_x = f32::NEG_INFINITY;
        let mut c_max_y = f32::NEG_INFINITY;
        for mut pt in corners {
            self.viewport_ts.map_point(&mut pt);
            if !pt.x.is_finite() || !pt.y.is_finite() {
                return Some((0, 0, cw, ch));
            }
            c_min_x = c_min_x.min(pt.x);
            c_min_y = c_min_y.min(pt.y);
            c_max_x = c_max_x.max(pt.x);
            c_max_y = c_max_y.max(pt.y);
        }
        let layer_pad = layer_blur_radius.map_or(0_i64, |r| {
            (f64::from(clamp_effect_sigma(r, self.scale)) * 3.0)
                .ceil()
                .clamp(0.0, 256.0) as i64
        });
        let bg_pad = occ
            .node
            .effects
            .iter()
            .filter(|e| e.visible)
            .filter_map(|e| match e.kind {
                EffectKind::BackgroundBlur { radius } => Some(
                    (f64::from(clamp_effect_sigma(radius, self.scale)) * 3.0)
                        .ceil()
                        .clamp(0.0, 256.0) as i64,
                ),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let extra_pad = layer_pad.max(bg_pad) + 4;
        let min_x = (f64::from(c_min_x).floor().clamp(-1e9, 1e9) as i64 - extra_pad).max(0);
        let min_y = (f64::from(c_min_y).floor().clamp(-1e9, 1e9) as i64 - extra_pad).max(0);
        let max_x =
            (f64::from(c_max_x).ceil().clamp(-1e9, 1e9) as i64 + extra_pad).min(i64::from(cw));
        let max_y =
            (f64::from(c_max_y).ceil().clamp(-1e9, 1e9) as i64 + extra_pad).min(i64::from(ch));
        if min_x >= max_x || min_y >= max_y {
            return None;
        }
        Some((
            min_x as i32,
            min_y as i32,
            (max_x - min_x) as u32,
            (max_y - min_y) as u32,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn blur_and_blend_pass_through_roi(
        &mut self,
        target: &mut Pixmap,
        blended: &Pixmap,
        roi_x: i32,
        roi_y: i32,
        sigma: f32,
        alpha: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let rw = blended.width() as usize;
        let rh = blended.height() as usize;
        if rw == 0 || rh == 0 {
            return Ok(());
        }
        let radius = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as usize;
        let size = radius * 2 + 1;
        let mut kernel = Vec::with_capacity(size);
        let denom = 2.0 * sigma * sigma;
        let mut sum = 0.0_f32;
        for i in 0..size {
            let d = i as f32 - radius as f32;
            let weight = (-(d * d) / denom).exp();
            kernel.push(weight);
            sum += weight;
        }
        if sum > 0.0 {
            for weight in &mut kernel {
                *weight /= sum;
            }
        }

        let ring_len = size.min(rh);
        let ring_elems = ring_len.checked_mul(rw).ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        })?;
        let ring_bytes = ring_elems
            .checked_mul(std::mem::size_of::<[i16; 4]>())
            .and_then(|b| b.checked_add(rw.saturating_mul(std::mem::size_of::<[f32; 4]>())))
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        let _ring_res = self.try_reserve_evicting(ring_bytes)?;

        const Q_SCALE: f32 = 64.0;
        const INV_Q_SCALE: f32 = 1.0 / 64.0;
        let mut ring: Vec<[i16; 4]> = vec![[0_i16; 4]; ring_elems];
        let mut row_delta: Vec<[f32; 4]> = vec![[0.0_f32; 4]; rw];
        let cw_usize = cw as usize;
        let rx_usize = roi_x as usize;
        let ry_usize = roi_y as usize;
        let r_isize = radius as isize;
        let rw_isize = rw as isize;
        let rh_isize = rh as isize;
        let blended_pixels = blended.pixels();
        let clip_data = clip_mask.and_then(|m| {
            if m.width() == cw && m.height() == ch {
                Some(m.data())
            } else {
                None
            }
        });

        let fill_horiz_row = |src_y: usize,
                              target_pixels: &[PremultipliedColorU8],
                              row_delta: &mut [[f32; 4]],
                              ring: &mut [[i16; 4]]| {
            let t_row = (ry_usize + src_y) * cw_usize + rx_usize;
            let b_row = src_y * rw;
            for (x, slot) in row_delta.iter_mut().enumerate() {
                let bp = blended_pixels[b_row + x];
                let tp = target_pixels[t_row + x];
                *slot = [
                    f32::from(bp.red()) - f32::from(tp.red()),
                    f32::from(bp.green()) - f32::from(tp.green()),
                    f32::from(bp.blue()) - f32::from(tp.blue()),
                    f32::from(bp.alpha()) - f32::from(tp.alpha()),
                ];
            }
            let ring_row = (src_y % ring_len) * rw;
            for x in 0..rw {
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sx = (x as isize + ki as isize - r_isize).clamp(0, rw_isize - 1) as usize;
                    let px = row_delta[sx];
                    acc[0] += px[0] * weight;
                    acc[1] += px[1] * weight;
                    acc[2] += px[2] * weight;
                    acc[3] += px[3] * weight;
                }
                ring[ring_row + x] = [
                    (acc[0] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                    (acc[1] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                    (acc[2] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                    (acc[3] * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16,
                ];
            }
        };

        let target_pixels = target.pixels_mut();
        let prefill_end = radius.min(rh - 1);
        for sy in 0..=prefill_end {
            fill_horiz_row(sy, target_pixels, &mut row_delta, &mut ring);
        }

        for y in 0..rh {
            if y > 0 && y + radius < rh {
                fill_horiz_row(y + radius, target_pixels, &mut row_delta, &mut ring);
            }
            let dst_row = (ry_usize + y) * cw_usize;
            for x in 0..rw {
                let dst_idx = dst_row + rx_usize + x;
                let eff_alpha = match clip_data {
                    Some(cd) => {
                        let cov = cd[dst_idx];
                        if cov == 0 {
                            continue;
                        }
                        alpha * (f32::from(cov) / 255.0)
                    }
                    None => alpha,
                };
                if eff_alpha <= 0.0 {
                    continue;
                }
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sy = (y as isize + ki as isize - r_isize).clamp(0, rh_isize - 1) as usize;
                    let q = ring[(sy % ring_len) * rw + x];
                    acc[0] += f32::from(q[0]) * weight;
                    acc[1] += f32::from(q[1]) * weight;
                    acc[2] += f32::from(q[2]) * weight;
                    acc[3] += f32::from(q[3]) * weight;
                }
                let d0 = acc[0] * INV_Q_SCALE;
                let d1 = acc[1] * INV_Q_SCALE;
                let d2 = acc[2] * INV_Q_SCALE;
                let d3 = acc[3] * INV_Q_SCALE;
                let dst = &mut target_pixels[dst_idx];
                let na = (f32::from(dst.alpha()) + eff_alpha * d3)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let max_c = f32::from(na);
                let nr = (f32::from(dst.red()) + eff_alpha * d0)
                    .round()
                    .clamp(0.0, max_c) as u8;
                let ng = (f32::from(dst.green()) + eff_alpha * d1)
                    .round()
                    .clamp(0.0, max_c) as u8;
                let nb = (f32::from(dst.blue()) + eff_alpha * d2)
                    .round()
                    .clamp(0.0, max_c) as u8;
                *dst = PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                    .unwrap_or(PremultipliedColorU8::TRANSPARENT);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_isolated_normal_with_bg_blur(
        &mut self,
        target: &mut Pixmap,
        layer: &Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        opacity: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let bg_region = if let Some(path) = build_node_path(node, w, h)?
            && let Some(transformed) = path.transform(world_ts)
        {
            let max_pad = node
                .effects
                .iter()
                .filter(|e| e.visible)
                .filter_map(|e| match e.kind {
                    EffectKind::BackgroundBlur { radius } => {
                        let sigma = clamp_effect_sigma(radius, self.scale);
                        (sigma > 0.05)
                            .then_some((f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64 + 1)
                    }
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            if max_pad > 0 {
                let b = transformed.bounds();
                let min_x = (f64::from(b.left()).floor().clamp(-1e9, 1e9) as i64 - max_pad).max(0);
                let min_y = (f64::from(b.top()).floor().clamp(-1e9, 1e9) as i64 - max_pad).max(0);
                let max_x = (f64::from(b.right()).ceil().clamp(-1e9, 1e9) as i64 + max_pad)
                    .min(i64::from(cw));
                let max_y = (f64::from(b.bottom()).ceil().clamp(-1e9, 1e9) as i64 + max_pad)
                    .min(i64::from(ch));
                if min_x < max_x && min_y < max_y {
                    let rw = (max_x - min_x) as u32;
                    let rh = (max_y - min_y) as u32;
                    if let Some(rect) = IntRect::from_xywh(min_x as i32, min_y as i32, rw, rh) {
                        let bg_bytes = (rw as usize)
                            .checked_mul(rh as usize)
                            .and_then(|p| p.checked_mul(4))
                            .unwrap_or(usize::MAX);
                        let bg_res = self.try_reserve_evicting(bg_bytes)?;
                        if let Some(mut bg_sub) = target.clone_rect(rect) {
                            let local_world_ts =
                                world_ts.post_translate(-(min_x as f32), -(min_y as f32));
                            self.apply_background_blurs(
                                &mut bg_sub,
                                node,
                                w,
                                h,
                                local_world_ts,
                                None,
                                1.0,
                            )?;
                            Some((
                                min_x as usize,
                                min_y as usize,
                                rw as usize,
                                rh as usize,
                                bg_sub,
                                bg_res,
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let Some((bx, by, brw, brh, bg_sub, _bg_res)) = bg_region else {
            let pp = PixmapPaint {
                opacity,
                blend_mode: SkiaBlendMode::SourceOver,
                quality: FilterQuality::Nearest,
            };
            target.draw_pixmap(0, 0, layer.as_ref(), &pp, Transform::identity(), clip_mask);
            return Ok(());
        };

        let cw_usize = cw as usize;
        let ch_usize = ch as usize;
        let bx_end = bx + brw;
        let by_end = by + brh;
        let clip_data = clip_mask.and_then(|m| {
            if m.width() == cw && m.height() == ch {
                Some(m.data())
            } else {
                None
            }
        });
        let bg_pixels = bg_sub.pixels();
        let fg_pixels = layer.pixels();
        let dst_pixels = target.pixels_mut();

        for y in 0..ch_usize {
            let row = y * cw_usize;
            let in_bg_y = y >= by && y < by_end;
            let bg_row = if in_bg_y { (y - by) * brw } else { 0 };
            for x in 0..cw_usize {
                let idx = row + x;
                let fg_px = fg_pixels[idx];
                let in_bg = in_bg_y && x >= bx && x < bx_end;
                let dst_px = dst_pixels[idx];
                let bg_px = if in_bg {
                    bg_pixels[bg_row + (x - bx)]
                } else {
                    dst_px
                };
                if fg_px.alpha() == 0 && bg_px == dst_px {
                    continue;
                }
                let eff_alpha = match clip_data {
                    Some(cd) => {
                        let cov = cd[idx];
                        if cov == 0 {
                            continue;
                        }
                        opacity * (f32::from(cov) / 255.0)
                    }
                    None => opacity,
                };
                if eff_alpha <= 0.0 {
                    continue;
                }
                let full_out = source_over_premul(fg_px, bg_px);
                dst_pixels[idx] = lerp_premul_pixel(dst_px, full_out, eff_alpha);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_occurrence(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_ts: Transform,
        parent_origin: Option<(f32, f32)>,
        override_world_ts: Option<Transform>,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let Some(resolved_occ) = resolve_occurrence(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ_id,
            source_id,
        ) else {
            return Ok(());
        };
        let node = resolved_occ.node.as_ref();
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }

        let (abs_x, abs_y, w, h) = resolve_occurrence_box(
            self.rasterizer.resolved,
            &resolved_occ.occ_id,
            node,
            parent_origin,
        );
        let world_ts = self.resolve_occurrence_canvas_transform(
            &resolved_occ.occ_id,
            node,
            parent_ts,
            parent_origin,
            override_world_ts,
            abs_x,
            abs_y,
            w,
            h,
        );

        let layer_blur_radius =
            node.effects
                .iter()
                .filter(|e| e.visible)
                .find_map(|e| match e.kind {
                    EffectKind::LayerBlur { radius } if radius.is_finite() && radius > 0.0 => {
                        Some(radius)
                    }
                    _ => None,
                });
        for effect in &node.effects {
            if effect.visible
                && let EffectKind::Exotic { kind, .. } = &effect.kind
            {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedEffectDiagnostic".to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message: format!(
                        "unsupported exotic effect `{kind}` skipped during rasterization"
                    ),
                });
            }
        }

        if node.blend_mode == BlendMode::PassThrough
            && (layer_blur_radius.is_some() || (node.opacity - 1.0).abs() > 1e-4)
        {
            let cw = target.width();
            let ch = target.height();
            let Some((roi_x, roi_y, roi_w, roi_h)) = self.compute_pass_through_roi(
                &resolved_occ,
                world_ts,
                (abs_x, abs_y),
                w,
                h,
                cw,
                ch,
                layer_blur_radius,
            ) else {
                return Ok(());
            };
            let (mut blended, blended_res) = self.alloc_pixmap_evicting(roi_w, roi_h)?;
            {
                let target_data = target.data();
                let blended_data = blended.data_mut();
                let cw_usize = cw as usize;
                let rw_usize = roi_w as usize;
                let rx_usize = roi_x as usize;
                let ry_usize = roi_y as usize;
                for ly in 0..roi_h as usize {
                    let src_off = ((ry_usize + ly) * cw_usize + rx_usize) * 4;
                    let dst_off = ly * rw_usize * 4;
                    blended_data[dst_off..dst_off + rw_usize * 4]
                        .copy_from_slice(&target_data[src_off..src_off + rw_usize * 4]);
                }
            }

            let saved_viewport_ts = self.viewport_ts;
            self.viewport_ts = saved_viewport_ts.post_translate(-(roi_x as f32), -(roi_y as f32));
            let roi_world_ts = world_ts.post_translate(-(roi_x as f32), -(roi_y as f32));
            let render_res = (|| -> DesignResult<()> {
                self.apply_background_blurs(&mut blended, node, w, h, roi_world_ts, None, 1.0)?;
                self.render_node_content_without_bg_blur(
                    &mut blended,
                    &resolved_occ.occ_id,
                    &resolved_occ.source_id,
                    node,
                    &resolved_occ.children,
                    roi_world_ts,
                    (abs_x, abs_y),
                    w,
                    h,
                    None,
                )
            })();
            self.viewport_ts = saved_viewport_ts;
            render_res?;

            let alpha = node.opacity.clamp(0.0, 1.0);
            if let Some(radius) = layer_blur_radius {
                let sigma = clamp_effect_sigma(radius, self.scale);
                if sigma > 0.05 {
                    self.blur_and_blend_pass_through_roi(
                        target, &blended, roi_x, roi_y, sigma, alpha, clip_mask,
                    )?;
                    drop(blended);
                    drop(blended_res);
                    return Ok(());
                }
            }

            let cw_usize = cw as usize;
            let rw_usize = roi_w as usize;
            let rx_usize = roi_x as usize;
            let ry_usize = roi_y as usize;
            let clip_data = clip_mask.and_then(|m| {
                if m.width() == cw && m.height() == ch {
                    Some(m.data())
                } else {
                    None
                }
            });
            let blended_pixels = blended.pixels();
            let target_pixels = target.pixels_mut();
            for ly in 0..roi_h as usize {
                let dst_row = (ry_usize + ly) * cw_usize;
                let src_row = ly * rw_usize;
                for lx in 0..rw_usize {
                    let dst_idx = dst_row + rx_usize + lx;
                    let eff_alpha = match clip_data {
                        Some(cd) => {
                            let cov = cd[dst_idx];
                            if cov == 0 {
                                continue;
                            }
                            alpha * (f32::from(cov) / 255.0)
                        }
                        None => alpha,
                    };
                    if eff_alpha <= 0.0 {
                        continue;
                    }
                    let dst = &mut target_pixels[dst_idx];
                    let src = blended_pixels[src_row + lx];
                    if *dst == src {
                        continue;
                    }
                    *dst = lerp_premul_pixel(*dst, src, eff_alpha);
                }
            }
            drop(blended);
            drop(blended_res);
            return Ok(());
        }

        let has_children = !resolved_occ.children.is_empty();
        let needs_isolation = layer_blur_radius.is_some()
            || (node.opacity - 1.0).abs() > 1e-4
            || match node.blend_mode {
                BlendMode::PassThrough => false,
                BlendMode::Normal => has_children,
                _ => true,
            };

        if !needs_isolation {
            return self.render_node_content(
                target,
                &resolved_occ.occ_id,
                &resolved_occ.source_id,
                node,
                &resolved_occ.children,
                world_ts,
                (abs_x, abs_y),
                w,
                h,
                clip_mask,
            );
        }

        let opacity = node.opacity.clamp(0.0, 1.0);
        let has_bg_blur = node.effects.iter().any(|e| {
            e.visible
                && matches!(e.kind, EffectKind::BackgroundBlur { radius } if radius.is_finite() && radius > 0.0)
        });

        let (mut layer, _layer_res) =
            self.alloc_pixmap_evicting(target.width(), target.height())?;
        self.render_node_content_without_bg_blur(
            &mut layer,
            &resolved_occ.occ_id,
            &resolved_occ.source_id,
            node,
            &resolved_occ.children,
            world_ts,
            (abs_x, abs_y),
            w,
            h,
            None,
        )?;

        if let Some(radius) = layer_blur_radius {
            let sigma = clamp_effect_sigma(radius, self.scale);
            self.run_with_image_eviction_retry(|budget| {
                paint::gaussian_blur_pixmap(&mut layer, sigma, budget)
            })?;
        }

        if has_bg_blur && node.blend_mode == BlendMode::Normal {
            return self.composite_isolated_normal_with_bg_blur(
                target, &layer, node, w, h, world_ts, opacity, clip_mask,
            );
        }

        if has_bg_blur {
            self.apply_background_blurs(target, node, w, h, world_ts, clip_mask, opacity)?;
        }

        if paint::is_custom_blend_mode(node.blend_mode) {
            paint::composite_custom_blend(
                target,
                &layer,
                0,
                0,
                opacity,
                node.blend_mode,
                clip_mask,
            );
        } else {
            let pp = PixmapPaint {
                opacity,
                blend_mode: paint::map_blend_mode(node.blend_mode),
                quality: FilterQuality::Nearest,
            };
            target.draw_pixmap(0, 0, layer.as_ref(), &pp, Transform::identity(), clip_mask);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node_content(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        self.apply_background_blurs(target, node, w, h, world_ts, clip_mask, 1.0)?;
        self.render_node_content_without_bg_blur(
            target, occ_id, source_id, node, children, world_ts, abs_origin, w, h, clip_mask,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node_content_without_bg_blur(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        if node.kind == NodeKind::BooleanOperation {
            return self.render_boolean_operation(
                target, node, children, world_ts, abs_origin, w, h, clip_mask,
            );
        }

        let shape_path = build_node_path(node, w, h)?;
        let fill_rule = resolve_fill_rule(node);

        if let Some(path) = &shape_path {
            self.apply_drop_shadows(target, node, path, fill_rule, world_ts, clip_mask)?;
        }

        match node.kind {
            NodeKind::Text => {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                let rendered_saved = self.is_saved_text_glyphs_valid(occ_id, source_id, node)
                    && self.render_prepared_text_glyphs(
                        target, occ_id, source_id, node, w, h, world_ts, clip_mask,
                    )?;
                if !rendered_saved && let Some(text) = &node.text {
                    self.render_text(target, node, text, w, h, world_ts, clip_mask)?;
                }
            }
            NodeKind::TextPath => {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                let saved_valid = self.is_saved_text_glyphs_valid(occ_id, source_id, node);
                let rendered_saved = saved_valid
                    && (self
                        .render_preserved_text_path_glyphs(target, node, world_ts, clip_mask)?
                        || self.render_prepared_text_glyphs(
                            target, occ_id, source_id, node, w, h, world_ts, clip_mask,
                        )?);
                if !rendered_saved {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "TextPathFallback".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: "TextPath rendered using linear text fallback".to_owned(),
                    });
                    if let Some(text) = &node.text {
                        self.render_text(target, node, text, w, h, world_ts, clip_mask)?;
                    }
                }
            }
            NodeKind::Icon => {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                self.render_icon(target, node, w, h, world_ts, clip_mask)?;
            }
            _ => {
                let mut baked_stroke_paths: Option<Vec<(Path, FillRule)>> = if node.kind
                    == NodeKind::Vector
                    && let Some(vec_data) = node.vector.as_ref()
                    && !vec_data.baked_stroke_paths.is_empty()
                {
                    let paths: Vec<(Path, FillRule)> = vec_data
                        .baked_stroke_paths
                        .iter()
                        .enumerate()
                        .filter_map(|(i, cmd)| {
                            let rule = vec_data
                                .baked_stroke_windings
                                .get(i)
                                .map_or(fill_rule, |w| fill_rule_from_str(w));
                            build_vector_path(std::slice::from_ref(cmd)).map(|p| (p, rule))
                        })
                        .collect();
                    (!paths.is_empty()).then_some(paths)
                } else {
                    None
                };
                let mut _legacy_baked_paths_res: Option<MemoryReservation> = None;
                if baked_stroke_paths.is_none()
                    && node.kind == NodeKind::Vector
                    && let Some(vec_data) = node.vector.as_ref()
                    && !vec_data.stroke_path_commands.is_empty()
                    && let Some(preserved) = self.rasterizer.doc.preserved.as_ref()
                    && let Some(guid) = node
                        .wire_guid
                        .or_else(|| preserved.source_to_wire.get(&node.id).copied())
                    && let Some((matched, _matched_res)) =
                        crate::kiwi::convert::match_preserved_stroke_geometry_from_preserved(
                            preserved,
                            guid,
                            &vec_data.stroke_path_commands,
                            &self.budget,
                        )?
                {
                    let est_paths_bytes = vec_data
                        .stroke_path_commands
                        .iter()
                        .try_fold(0_usize, |acc, cmd| {
                            let path_est = cmd
                                .len()
                                .checked_mul(16)?
                                .max(128)
                                .checked_add(std::mem::size_of::<(Path, FillRule)>())?;
                            acc.checked_add(path_est)
                        })
                        .ok_or(DesignError::LimitExceeded {
                            limit: "MAX_PEAK_REQUEST_BYTES",
                            actual: u64::MAX,
                            max: self.budget.limit_bytes() as u64,
                        })?;
                    let mut paths_res = self.budget.try_reserve(est_paths_bytes)?;
                    let mut paths: Vec<(Path, FillRule)> = Vec::new();
                    paths.reserve_exact(vec_data.stroke_path_commands.len());
                    let mut retained_path_heap = 0_usize;
                    for (cmd, (rule, _)) in vec_data.stroke_path_commands.iter().zip(matched.iter())
                    {
                        if let Some(p) = build_vector_path(std::slice::from_ref(cmd)) {
                            let verbs_cap = p
                                .verbs()
                                .len()
                                .checked_next_power_of_two()
                                .unwrap_or(usize::MAX)
                                .max(4);
                            let points_cap = p
                                .points()
                                .len()
                                .checked_next_power_of_two()
                                .unwrap_or(usize::MAX)
                                .max(4);
                            let path_heap = points_cap
                                .checked_mul(std::mem::size_of::<tiny_skia::Point>())
                                .and_then(|b| b.checked_add(verbs_cap))
                                .ok_or(DesignError::LimitExceeded {
                                    limit: "MAX_PEAK_REQUEST_BYTES",
                                    actual: u64::MAX,
                                    max: self.budget.limit_bytes() as u64,
                                })?;
                            retained_path_heap = retained_path_heap.checked_add(path_heap).ok_or(
                                DesignError::LimitExceeded {
                                    limit: "MAX_PEAK_REQUEST_BYTES",
                                    actual: u64::MAX,
                                    max: self.budget.limit_bytes() as u64,
                                },
                            )?;
                            paths.push((p, fill_rule_from_str(rule)));
                        }
                    }
                    let vec_backing = paths
                        .capacity()
                        .checked_mul(std::mem::size_of::<(Path, FillRule)>())
                        .ok_or(DesignError::LimitExceeded {
                            limit: "MAX_PEAK_REQUEST_BYTES",
                            actual: u64::MAX,
                            max: self.budget.limit_bytes() as u64,
                        })?;
                    let total_retained = retained_path_heap.checked_add(vec_backing).ok_or(
                        DesignError::LimitExceeded {
                            limit: "MAX_PEAK_REQUEST_BYTES",
                            actual: u64::MAX,
                            max: self.budget.limit_bytes() as u64,
                        },
                    )?;
                    if total_retained > paths_res.bytes() {
                        paths_res.resize(total_retained)?;
                    }
                    if !paths.is_empty() {
                        _legacy_baked_paths_res = Some(paths_res);
                        baked_stroke_paths = Some(paths);
                    }
                }
                let vector_stroke_path =
                    if node.kind == NodeKind::Vector && baked_stroke_paths.is_none() {
                        node.vector
                            .as_ref()
                            .filter(|v| !v.stroke_path_commands.is_empty())
                            .and_then(|v| build_vector_path(&v.stroke_path_commands))
                    } else {
                        None
                    };
                if shape_path.is_some()
                    || baked_stroke_paths.is_some()
                    || vector_stroke_path.is_some()
                {
                    if let Some(path) = &shape_path {
                        let mixed_fill_paths: Option<Vec<(Path, FillRule)>> = if node.kind
                            == NodeKind::Vector
                            && let Some(vec_data) = node.vector.as_ref()
                            && !vec_data.path_winding_rules.is_empty()
                            && vec_data.path_winding_rules.len() == vec_data.path_commands.len()
                        {
                            Some(
                                vec_data
                                    .path_commands
                                    .iter()
                                    .zip(vec_data.path_winding_rules.iter())
                                    .filter_map(|(cmd, rule)| {
                                        build_vector_path(std::slice::from_ref(cmd))
                                            .map(|p| (p, fill_rule_from_str(rule)))
                                    })
                                    .collect(),
                            )
                        } else {
                            None
                        };
                        for fill in &node.fills {
                            if let Some(sub_paths) = &mixed_fill_paths {
                                for (sub_path, sub_rule) in sub_paths {
                                    self.dispatch_paint_fill(
                                        target,
                                        sub_path,
                                        *sub_rule,
                                        world_ts,
                                        w,
                                        h,
                                        clip_mask,
                                        fill,
                                        node.id.as_str(),
                                    )?;
                                }
                            } else {
                                self.dispatch_paint_fill(
                                    target,
                                    path,
                                    fill_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    fill,
                                    node.id.as_str(),
                                )?;
                            }
                        }
                        if node.kind == NodeKind::Image
                            && node.fills.is_empty()
                            && let Some(asset_hash) = &node.image_asset
                        {
                            self.ensure_image_decoded(asset_hash, node.id.as_str())?;
                            if self.decoded_images.contains_key(asset_hash) {
                                let synthetic = Paint {
                                    visible: true,
                                    opacity: 1.0,
                                    blend_mode: BlendMode::Normal,
                                    kind: PaintKind::Image {
                                        asset_hash: asset_hash.clone(),
                                        scale_mode: crate::ir::ImageScaleMode::Fill,
                                        image_transform: None,
                                        scaling_factor: 1.0,
                                        filters: None,
                                    },
                                };
                                self.dispatch_paint_fill(
                                    target,
                                    path,
                                    fill_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    &synthetic,
                                    node.id.as_str(),
                                )?;
                            }
                        }
                        self.apply_inner_shadows(
                            target, node, path, fill_rule, world_ts, clip_mask,
                        )?;
                    } else {
                        collect_node_paint_diagnostics(node, true, false, &mut self.diagnostics);
                    }
                    if let Some(baked) = &baked_stroke_paths {
                        for stroke in &node.strokes {
                            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                                continue;
                            }
                            for (sub_path, sub_rule) in baked {
                                self.dispatch_paint_fill(
                                    target,
                                    sub_path,
                                    *sub_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    &stroke.paint,
                                    node.id.as_str(),
                                )?;
                            }
                        }
                    } else if let Some(stroke_path) =
                        vector_stroke_path.as_ref().or(shape_path.as_ref())
                    {
                        let force_center = vector_stroke_path.is_some()
                            && !stroke_path
                                .segments()
                                .any(|s| matches!(s, PathSegment::Close));
                        for stroke in &node.strokes {
                            if force_center && stroke.align != StrokeAlign::Center {
                                let mut centered = stroke.clone();
                                centered.align = StrokeAlign::Center;
                                self.dispatch_paint_stroke(
                                    target,
                                    stroke_path,
                                    fill_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    node,
                                    &centered,
                                )?;
                            } else {
                                self.dispatch_paint_stroke(
                                    target,
                                    stroke_path,
                                    fill_rule,
                                    world_ts,
                                    w,
                                    h,
                                    clip_mask,
                                    node,
                                    stroke,
                                )?;
                            }
                        }
                    }
                } else {
                    collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
                }
            }
        }

        if children.is_empty() {
            return Ok(());
        }
        let mut ordered_children = children.to_vec();
        if node
            .auto_layout
            .as_ref()
            .is_some_and(|al| al.reverse_z_index)
        {
            ordered_children.reverse();
        }

        let own_clip = if node.clips_content {
            let Some(path) = &shape_path else {
                return Ok(());
            };
            let (mut mask, res) = self.alloc_mask_evicting(target.width(), target.height())?;
            mask.fill_path(path, fill_rule, true, world_ts);
            if let Some(parent_mask) = clip_mask {
                intersect_mask_in_place(&mut mask, parent_mask);
            }
            Some((mask, res))
        } else {
            None
        };
        let active_clip = own_clip.as_ref().map_or(clip_mask, |(m, _)| Some(m));

        self.render_children_with_masks(
            target,
            &ordered_children,
            world_ts,
            Some(abs_origin),
            active_clip,
        )
    }

    fn render_children_with_masks(
        &mut self,
        target: &mut Pixmap,
        ordered: &[(OccurrenceId, NodeId)],
        parent_ts: Transform,
        parent_origin: Option<(f32, f32)>,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let mut idx = 0;
        while idx < ordered.len() {
            let (ref child_occ, ref child_src) = ordered[idx];
            let Some(child_resolved) = resolve_occurrence(
                self.rasterizer.doc,
                self.rasterizer.resolved,
                child_occ,
                child_src,
            ) else {
                idx += 1;
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible {
                idx += 1;
                continue;
            }
            if is_active_sibling_mask(child_node) {
                let (mut sib_mask, _mask_res) = self.build_sibling_mask(
                    &child_resolved.occ_id,
                    &child_resolved.source_id,
                    child_node,
                    parent_ts,
                    parent_origin,
                    target.width(),
                    target.height(),
                )?;
                if let Some(parent_clip) = clip_mask {
                    intersect_mask_in_place(&mut sib_mask, parent_clip);
                }

                let (mut masked_group, _group_res) =
                    self.alloc_pixmap_evicting(target.width(), target.height())?;
                idx += 1;
                while idx < ordered.len() {
                    let (ref next_occ, ref next_src) = ordered[idx];
                    let next_is_mask = resolve_occurrence(
                        self.rasterizer.doc,
                        self.rasterizer.resolved,
                        next_occ,
                        next_src,
                    )
                    .is_some_and(|o| is_active_sibling_mask(&o.node));
                    if next_is_mask {
                        break;
                    }
                    self.render_occurrence(
                        &mut masked_group,
                        next_occ,
                        next_src,
                        parent_ts,
                        parent_origin,
                        None,
                        None,
                    )?;
                    idx += 1;
                }
                masked_group.apply_mask(&sib_mask);
                let pp = PixmapPaint {
                    opacity: 1.0,
                    blend_mode: SkiaBlendMode::SourceOver,
                    quality: FilterQuality::Nearest,
                };
                target.draw_pixmap(
                    0,
                    0,
                    masked_group.as_ref(),
                    &pp,
                    Transform::identity(),
                    None,
                );
                continue;
            }
            if child_node.opacity <= 0.0 {
                idx += 1;
                continue;
            }
            self.render_occurrence(
                target,
                child_occ,
                child_src,
                parent_ts,
                parent_origin,
                None,
                clip_mask,
            )?;
            idx += 1;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_sibling_mask(
        &mut self,
        mask_occ: &OccurrenceId,
        mask_src: &NodeId,
        mask_node: &NodeRecord,
        parent_ts: Transform,
        parent_origin: Option<(f32, f32)>,
        width: u32,
        height: u32,
    ) -> DesignResult<(Mask, MemoryReservation)> {
        let mask_kind = mask_node.mask_kind.unwrap_or(MaskKind::Alpha);
        if mask_kind == MaskKind::Vector {
            let (mut mask, res) = self.alloc_mask_evicting(width, height)?;
            let (abs_x, abs_y, w, h) = resolve_occurrence_box(
                self.rasterizer.resolved,
                mask_occ,
                mask_node,
                parent_origin,
            );
            let world_ts = self.resolve_occurrence_canvas_transform(
                mask_occ,
                mask_node,
                parent_ts,
                parent_origin,
                None,
                abs_x,
                abs_y,
                w,
                h,
            );
            if let Some(path) = build_node_path(mask_node, w, h)? {
                mask.fill_path(&path, resolve_fill_rule(mask_node), true, world_ts);
            }
            return Ok((mask, res));
        }

        let (mut mask_pix, _pix_res) = self.alloc_pixmap_evicting(width, height)?;
        self.render_occurrence(
            &mut mask_pix,
            mask_occ,
            mask_src,
            parent_ts,
            parent_origin,
            None,
            None,
        )?;
        let mask_type = match mask_kind {
            MaskKind::Luminance => MaskType::Luminance,
            MaskKind::Alpha | MaskKind::Vector => MaskType::Alpha,
        };
        let mask_bytes = (width as usize).saturating_mul(height as usize);
        let mask_res = self.try_reserve_evicting(mask_bytes)?;
        let mask = Mask::from_pixmap(mask_pix.as_ref(), mask_type);
        Ok((mask, mask_res))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_boolean_mask(
        &mut self,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        cw: u32,
        ch: u32,
    ) -> DesignResult<Option<(Mask, MemoryReservation)>> {
        if children.is_empty() {
            return Ok(None);
        }
        let op = node.boolean_op.unwrap_or(BooleanOp::Union);
        let (mut acc_mask, acc_res) = self.alloc_mask_evicting(cw, ch)?;
        let mut has_first = false;

        for (child_occ, child_src) in children {
            let Some(child_resolved) = resolve_occurrence(
                self.rasterizer.doc,
                self.rasterizer.resolved,
                child_occ,
                child_src,
            ) else {
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let (cx, cy, cw_node, ch_node) = resolve_occurrence_box(
                self.rasterizer.resolved,
                &child_resolved.occ_id,
                child_node,
                Some(abs_origin),
            );
            let child_ts = self.resolve_occurrence_canvas_transform(
                &child_resolved.occ_id,
                child_node,
                world_ts,
                Some(abs_origin),
                None,
                cx,
                cy,
                cw_node,
                ch_node,
            );

            let rhs_opt = if child_node.kind == NodeKind::BooleanOperation {
                self.build_boolean_mask(
                    child_node,
                    &child_resolved.children,
                    child_ts,
                    (cx, cy),
                    cw,
                    ch,
                )?
            } else {
                let Some(child_path) = build_node_path(child_node, cw_node, ch_node)? else {
                    continue;
                };
                let rule = resolve_fill_rule(child_node);
                let (mut m, r) = self.alloc_mask_evicting(cw, ch)?;
                m.fill_path(&child_path, rule, true, child_ts);
                Some((m, r))
            };
            let Some((rhs_mask, _rhs_res)) = rhs_opt else {
                continue;
            };

            if !has_first {
                acc_mask.data_mut().copy_from_slice(rhs_mask.data());
                has_first = true;
            } else {
                combine_boolean_masks_in_place(acc_mask.data_mut(), rhs_mask.data(), op);
            }
        }
        if !has_first {
            return Ok(None);
        }
        Ok(Some((acc_mask, acc_res)))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_boolean_operation(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let Some((raw_mask, _raw_res)) =
            self.build_boolean_mask(node, children, world_ts, abs_origin, cw, ch)?
        else {
            if let Some(path) = node
                .vector
                .as_ref()
                .and_then(|v| build_vector_path(&v.path_commands))
            {
                let fill_rule = resolve_fill_rule(node);
                self.apply_drop_shadows(target, node, &path, fill_rule, world_ts, clip_mask)?;
                for fill in &node.fills {
                    self.dispatch_paint_fill(
                        target,
                        &path,
                        fill_rule,
                        world_ts,
                        w,
                        h,
                        clip_mask,
                        fill,
                        node.id.as_str(),
                    )?;
                }
                self.apply_inner_shadows(target, node, &path, fill_rule, world_ts, clip_mask)?;
                for stroke in &node.strokes {
                    self.dispatch_paint_stroke(
                        target, &path, fill_rule, world_ts, w, h, clip_mask, node, stroke,
                    )?;
                }
            } else {
                collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
            }
            return Ok(());
        };

        let Some(raw_bounds) = mask_nonzero_bounds(&raw_mask) else {
            collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
            return Ok(());
        };

        self.apply_drop_shadows_from_mask(target, node, &raw_mask, raw_bounds, clip_mask)?;

        let max_stroke_weight = node
            .strokes
            .iter()
            .filter(|s| {
                s.paint.visible && s.paint.opacity > 0.0 && s.weight.is_finite() && s.weight > 0.0
            })
            .map(|s| s.weight)
            .fold(0.0_f32, f32::max);
        let Some(paint_rect_path) = build_boolean_paint_rect_path(
            world_ts,
            w,
            h,
            raw_bounds,
            cw,
            ch,
            max_stroke_weight,
            self.scale,
        ) else {
            collect_node_paint_diagnostics(node, true, true, &mut self.diagnostics);
            return Ok(());
        };

        if !node.fills.is_empty() {
            let clipped_fill = if let Some(parent_clip) = clip_mask {
                let (mut m, r) = self.alloc_mask_evicting(cw, ch)?;
                m.data_mut().copy_from_slice(raw_mask.data());
                intersect_mask_in_place(&mut m, parent_clip);
                Some((m, r))
            } else {
                None
            };
            let fill_clip = clipped_fill.as_ref().map_or(&raw_mask, |(m, _)| m);
            for fill in &node.fills {
                self.dispatch_paint_fill(
                    target,
                    &paint_rect_path,
                    FillRule::Winding,
                    world_ts,
                    w,
                    h,
                    Some(fill_clip),
                    fill,
                    node.id.as_str(),
                )?;
            }
        }

        self.apply_inner_shadows_from_mask(target, node, &raw_mask, raw_bounds, clip_mask)?;

        self.paint_boolean_strokes_from_mask(
            target,
            node,
            &raw_mask,
            raw_bounds,
            &paint_rect_path,
            world_ts,
            w,
            h,
            clip_mask,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_drop_shadows_from_mask(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        raw_mask: &Mask,
        raw_bounds: (i32, i32, i32, i32),
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let cw_usize = cw as usize;
        let max_spread = cw.max(ch).max(1) as i64;
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                show_shadow_behind_node,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_i64 = scaled_effect_i64(spread, self.scale, max_spread);
            let spread_px = spread_i64 as i32;
            let ox_i64 = scaled_effect_i64(offset_x, self.scale, MAX_EFFECT_COORD_I64);
            let oy_i64 = scaled_effect_i64(offset_y, self.scale, MAX_EFFECT_COORD_I64);
            let blur_pad = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64;
            let pad_i64 = blur_pad + spread_i64.saturating_abs() + 2;

            let s_min_x = (bx0_i + ox_i64 - pad_i64).max(0);
            let s_min_y = (by0_i + oy_i64 - pad_i64).max(0);
            let s_max_x = (bx1_i + ox_i64 + pad_i64).min(cw_i64);
            let s_max_y = (by1_i + oy_i64 + pad_i64).min(ch_i64);
            if s_min_x >= s_max_x || s_min_y >= s_max_y {
                continue;
            }
            let min_x = s_min_x as i32;
            let min_y = s_min_y as i32;
            let rw = (s_max_x - s_min_x) as u32;
            let rh = (s_max_y - s_min_y) as u32;
            let rw_usize = rw as usize;

            let (mut shadow_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
            {
                let raw_data = raw_mask.data();
                let dst_data = shadow_mask.data_mut();
                for dy in 0..rh as i64 {
                    let sy = s_min_y + dy - oy_i64;
                    if sy < 0 || sy >= ch_i64 {
                        continue;
                    }
                    let src_row = (sy as usize) * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    for dx in 0..rw as i64 {
                        let sx = s_min_x + dx - ox_i64;
                        if sx >= 0 && sx < cw_i64 {
                            dst_data[dst_row + dx as usize] = raw_data[src_row + sx as usize];
                        }
                    }
                }
            }

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(shadow_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(shadow_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }

            if !show_shadow_behind_node {
                let raw_data = raw_mask.data();
                let dst_data = shadow_mask.data_mut();
                for dy in 0..rh as usize {
                    let ty = min_y as usize + dy;
                    let src_row = ty * cw_usize;
                    let dst_row = dy * rw_usize;
                    for dx in 0..rw_usize {
                        let tx = min_x as usize + dx;
                        let na = raw_data[src_row + tx];
                        if na != 0 {
                            let sa = &mut dst_data[dst_row + dx];
                            *sa = ((u16::from(*sa) * u16::from(255 - na) + 127) / 255) as u8;
                        }
                    }
                }
            }

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&shadow_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_inner_shadows_from_mask(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        raw_mask: &Mask,
        raw_bounds: (i32, i32, i32, i32),
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let has_inner_shadow = node
            .effects
            .iter()
            .any(|e| e.visible && matches!(e.kind, EffectKind::InnerShadow { .. }));
        if !has_inner_shadow {
            return Ok(());
        }
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let cw_usize = cw as usize;
        let max_spread = cw.max(ch).max(1) as i64;
        let max_edge_i64 = i64::from(MAX_RENDER_EDGE);
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        // Keep a 1px virtual zero border so standalone shapes touching canvas edges still blur inward.
        let (mut min_x_i, mut max_x_i) = if (bx1_i - bx0_i) + 2 > max_edge_i64 {
            (bx0_i.max(0), bx1_i.min(cw_i64))
        } else {
            (bx0_i - 1, bx1_i + 1)
        };
        let (mut min_y_i, mut max_y_i) = if (by1_i - by0_i) + 2 > max_edge_i64 {
            (by0_i.max(0), by1_i.min(ch_i64))
        } else {
            (by0_i - 1, by1_i + 1)
        };
        if min_x_i >= max_x_i || min_y_i >= max_y_i {
            return Ok(());
        }
        if ((max_x_i - min_x_i) as u64).saturating_mul((max_y_i - min_y_i) as u64)
            > MAX_RENDER_PIXELS
        {
            min_x_i = bx0_i.max(0);
            max_x_i = bx1_i.min(cw_i64);
            min_y_i = by0_i.max(0);
            max_y_i = by1_i.min(ch_i64);
        }
        if min_x_i >= max_x_i || min_y_i >= max_y_i {
            return Ok(());
        }
        let min_x = min_x_i as i32;
        let min_y = min_y_i as i32;
        let rw = (max_x_i - min_x_i) as u32;
        let rh = (max_y_i - min_y_i) as u32;
        let rw_usize = rw as usize;

        let (mut shape_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
        {
            let raw_data = raw_mask.data();
            let dst_data = shape_mask.data_mut();
            let y_start = (-min_y_i).max(0);
            let y_end = (ch_i64 - min_y_i).min(i64::from(rh));
            let x_start = (-min_x_i).max(0);
            let x_end = (cw_i64 - min_x_i).min(i64::from(rw));
            if x_start < x_end {
                for dy in y_start..y_end {
                    let sy = (min_y_i + dy) as usize;
                    let src_row = sy * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    let sx0 = (min_x_i + x_start) as usize;
                    let sx1 = (min_x_i + x_end) as usize;
                    let dx0 = x_start as usize;
                    let dx1 = x_end as usize;
                    dst_data[dst_row + dx0..dst_row + dx1]
                        .copy_from_slice(&raw_data[src_row + sx0..src_row + sx1]);
                }
            }
        }

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_px = scaled_effect_i64(spread, self.scale, max_spread) as i32;
            let ox_i64 = scaled_effect_i64(offset_x, self.scale, MAX_EFFECT_COORD_I64);
            let oy_i64 = scaled_effect_i64(offset_y, self.scale, MAX_EFFECT_COORD_I64);

            let (mut inv_mask, _im_res) = self.alloc_mask_evicting(rw, rh)?;
            {
                let raw_data = raw_mask.data();
                let dst_data = inv_mask.data_mut();
                for dy in 0..rh as i64 {
                    let sy = min_y_i + dy - oy_i64;
                    if sy < 0 || sy >= ch_i64 {
                        continue;
                    }
                    let src_row = (sy as usize) * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    for dx in 0..rw as i64 {
                        let sx = min_x_i + dx - ox_i64;
                        if sx >= 0 && sx < cw_i64 {
                            dst_data[dst_row + dx as usize] = raw_data[src_row + sx as usize];
                        }
                    }
                }
            }
            inv_mask.invert();

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(inv_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(inv_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }
            intersect_mask_in_place(&mut inv_mask, &shape_mask);

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&inv_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_boolean_strokes_from_mask(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        raw_mask: &Mask,
        raw_bounds: (i32, i32, i32, i32),
        paint_rect_path: &Path,
        world_ts: Transform,
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let cw_usize = cw as usize;
        let max_edge_i64 = i64::from(MAX_RENDER_EDGE);
        let max_r = cw.max(ch).max(1) as i64;
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        for stroke in &node.strokes {
            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                continue;
            }
            if !stroke.weight.is_finite() || stroke.weight <= 0.0 {
                emit_unsupported_paint_diagnostic(
                    &stroke.paint,
                    node.id.as_str(),
                    false,
                    &mut self.diagnostics,
                );
                continue;
            }
            let w_px =
                (f64::from(stroke.weight) * f64::from(self.scale)).clamp(0.0, (max_r * 2) as f64);
            let (out_r, in_r) = match stroke.align {
                StrokeAlign::Inside => (0_i32, (w_px.round().clamp(1.0, max_r as f64)) as i32),
                StrokeAlign::Outside => ((w_px.round().clamp(1.0, max_r as f64)) as i32, 0_i32),
                StrokeAlign::Center => (
                    ((w_px * 0.5).ceil().clamp(1.0, max_r as f64)) as i32,
                    ((w_px * 0.5).floor().clamp(0.0, max_r as f64)) as i32,
                ),
            };
            let pad_i64 = i64::from(out_r.max(in_r)) + 1;
            let (mut buf_min_x, mut buf_max_x) = if (bx1_i - bx0_i) + 2 * pad_i64 > max_edge_i64 {
                ((bx0_i - pad_i64).max(0), (bx1_i + pad_i64).min(cw_i64))
            } else {
                (bx0_i - pad_i64, bx1_i + pad_i64)
            };
            let (mut buf_min_y, mut buf_max_y) = if (by1_i - by0_i) + 2 * pad_i64 > max_edge_i64 {
                ((by0_i - pad_i64).max(0), (by1_i + pad_i64).min(ch_i64))
            } else {
                (by0_i - pad_i64, by1_i + pad_i64)
            };
            if buf_min_x >= buf_max_x || buf_min_y >= buf_max_y {
                continue;
            }
            if ((buf_max_x - buf_min_x) as u64).saturating_mul((buf_max_y - buf_min_y) as u64)
                > MAX_RENDER_PIXELS
            {
                buf_min_x = (bx0_i - pad_i64).max(0);
                buf_max_x = (bx1_i + pad_i64).min(cw_i64);
                buf_min_y = (by0_i - pad_i64).max(0);
                buf_max_y = (by1_i + pad_i64).min(ch_i64);
            }
            if buf_min_x >= buf_max_x || buf_min_y >= buf_max_y {
                continue;
            }
            let bw = (buf_max_x - buf_min_x) as u32;
            let bh = (buf_max_y - buf_min_y) as u32;
            let bw_usize = bw as usize;
            let buf_bytes = bw_usize.saturating_mul(bh as usize);

            let base_res = self.try_reserve_evicting(buf_bytes)?;
            let mut base_buf = vec![0_u8; buf_bytes];
            {
                let raw_data = raw_mask.data();
                let y_start = (-buf_min_y).max(0);
                let y_end = (ch_i64 - buf_min_y).min(i64::from(bh));
                let x_start = (-buf_min_x).max(0);
                let x_end = (cw_i64 - buf_min_x).min(i64::from(bw));
                if x_start < x_end {
                    for dy in y_start..y_end {
                        let sy = (buf_min_y + dy) as usize;
                        let src_row = sy * cw_usize;
                        let dst_row = (dy as usize) * bw_usize;
                        let sx0 = (buf_min_x + x_start) as usize;
                        let sx1 = (buf_min_x + x_end) as usize;
                        let dx0 = x_start as usize;
                        let dx1 = x_end as usize;
                        base_buf[dst_row + dx0..dst_row + dx1]
                            .copy_from_slice(&raw_data[src_row + sx0..src_row + sx1]);
                    }
                }
            }

            let other_res = self.try_reserve_evicting(buf_bytes)?;
            let mut outer_buf = base_buf.clone();
            let mut inner_buf = base_buf;
            if out_r > 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(&mut outer_buf, bw, bh, out_r, budget)
                })?;
            }
            if in_r > 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(&mut inner_buf, bw, bh, -in_r, budget)
                })?;
            }

            let (mut stroke_mask, _sm_res) = self.alloc_mask_evicting(cw, ch)?;
            {
                let dst_data = stroke_mask.data_mut();
                let y_start = (-buf_min_y).max(0);
                let y_end = (ch_i64 - buf_min_y).min(i64::from(bh));
                let x_start = (-buf_min_x).max(0);
                let x_end = (cw_i64 - buf_min_x).min(i64::from(bw));
                for dy in y_start..y_end {
                    let ty = (buf_min_y + dy) as usize;
                    let dst_row = ty * cw_usize;
                    let src_row = (dy as usize) * bw_usize;
                    for dx in x_start..x_end {
                        let tx = (buf_min_x + dx) as usize;
                        let src_idx = src_row + dx as usize;
                        let o = u16::from(outer_buf[src_idx]);
                        let i = u16::from(inner_buf[src_idx]);
                        dst_data[dst_row + tx] = ((o * (255 - i) + 127) / 255) as u8;
                    }
                }
            }
            drop(outer_buf);
            drop(inner_buf);
            drop(other_res);
            drop(base_res);

            if let Some(parent_clip) = clip_mask {
                intersect_mask_in_place(&mut stroke_mask, parent_clip);
            }

            self.dispatch_paint_fill(
                target,
                paint_rect_path,
                FillRule::Winding,
                world_ts,
                w,
                h,
                Some(&stroke_mask),
                &stroke.paint,
                node.id.as_str(),
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_drop_shadows(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        path: &Path,
        fill_rule: FillRule,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let max_spread = cw.max(ch).max(1) as i64;
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                show_shadow_behind_node,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_i64 = scaled_effect_i64(spread, self.scale, max_spread);
            let spread_px = spread_i64 as i32;
            let ox_f64 = if offset_x.is_finite() && self.scale.is_finite() {
                (f64::from(offset_x) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };
            let oy_f64 = if offset_y.is_finite() && self.scale.is_finite() {
                (f64::from(offset_y) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };
            let blur_pad = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64;
            let pad_i64 = blur_pad + spread_i64.saturating_abs() + 2;

            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let s_min_x =
                ((f64::from(b.left()) + ox_f64).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let s_min_y =
                ((f64::from(b.top()) + oy_f64).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let s_max_x = ((f64::from(b.right()) + ox_f64).ceil().clamp(-1e9, 1e9) as i64
                + pad_i64)
                .min(cw_i64);
            let s_max_y = ((f64::from(b.bottom()) + oy_f64).ceil().clamp(-1e9, 1e9) as i64
                + pad_i64)
                .min(ch_i64);
            if s_min_x >= s_max_x || s_min_y >= s_max_y {
                continue;
            }
            let min_x = s_min_x as i32;
            let min_y = s_min_y as i32;
            let rw = (s_max_x - s_min_x) as u32;
            let rh = (s_max_y - s_min_y) as u32;

            let (mut shadow_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
            let shifted_ts = world_ts.post_translate(
                (ox_f64 - s_min_x as f64) as f32,
                (oy_f64 - s_min_y as f64) as f32,
            );
            shadow_mask.fill_path(path, fill_rule, true, shifted_ts);

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(shadow_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(shadow_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }

            if !show_shadow_behind_node {
                let (mut node_mask, _nm_res) = self.alloc_mask_evicting(rw, rh)?;
                let node_local_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
                node_mask.fill_path(path, fill_rule, true, node_local_ts);
                for (sa, &na) in shadow_mask
                    .data_mut()
                    .iter_mut()
                    .zip(node_mask.data().iter())
                {
                    *sa = ((u16::from(*sa) * u16::from(255 - na) + 127) / 255) as u8;
                }
            }

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&shadow_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_inner_shadows(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        path: &Path,
        fill_rule: FillRule,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let max_spread = cw.max(ch).max(1) as i64;
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_px = scaled_effect_i64(spread, self.scale, max_spread) as i32;
            let ox_f64 = if offset_x.is_finite() && self.scale.is_finite() {
                (f64::from(offset_x) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };
            let oy_f64 = if offset_y.is_finite() && self.scale.is_finite() {
                (f64::from(offset_y) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };

            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let min_x_i = (f64::from(b.left()).floor().clamp(-1e9, 1e9) as i64 - 1).max(0);
            let min_y_i = (f64::from(b.top()).floor().clamp(-1e9, 1e9) as i64 - 1).max(0);
            let max_x_i = (f64::from(b.right()).ceil().clamp(-1e9, 1e9) as i64 + 1).min(cw_i64);
            let max_y_i = (f64::from(b.bottom()).ceil().clamp(-1e9, 1e9) as i64 + 1).min(ch_i64);
            if min_x_i >= max_x_i || min_y_i >= max_y_i {
                continue;
            }
            let min_x = min_x_i as i32;
            let min_y = min_y_i as i32;
            let rw = (max_x_i - min_x_i) as u32;
            let rh = (max_y_i - min_y_i) as u32;

            let (mut shape_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
            let base_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
            shape_mask.fill_path(path, fill_rule, true, base_ts);

            let (mut inv_mask, _im_res) = self.alloc_mask_evicting(rw, rh)?;
            let shifted_ts = world_ts.post_translate(
                (ox_f64 - min_x_i as f64) as f32,
                (oy_f64 - min_y_i as f64) as f32,
            );
            inv_mask.fill_path(path, fill_rule, true, shifted_ts);
            inv_mask.invert();

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(inv_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(inv_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }
            intersect_mask_in_place(&mut inv_mask, &shape_mask);

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&inv_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_background_blurs(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
        opacity: f32,
    ) -> DesignResult<()> {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return Ok(());
        }
        let Some(path) = build_node_path(node, w, h)? else {
            return Ok(());
        };
        let fill_rule = resolve_fill_rule(node);
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::BackgroundBlur { radius } = effect.kind else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            if sigma <= 0.05 {
                continue;
            }
            let pad_i64 = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64 + 1;
            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let min_x_i = (f64::from(b.left()).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let min_y_i = (f64::from(b.top()).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let max_x_i =
                (f64::from(b.right()).ceil().clamp(-1e9, 1e9) as i64 + pad_i64).min(cw_i64);
            let max_y_i =
                (f64::from(b.bottom()).ceil().clamp(-1e9, 1e9) as i64 + pad_i64).min(ch_i64);
            if min_x_i >= max_x_i || min_y_i >= max_y_i {
                continue;
            }
            let min_x = min_x_i as i32;
            let min_y = min_y_i as i32;
            let rw = (max_x_i - min_x_i) as u32;
            let rh = (max_y_i - min_y_i) as u32;

            let Some(rect) = IntRect::from_xywh(min_x, min_y, rw, rh) else {
                continue;
            };
            let backdrop_bytes = (rw as usize)
                .checked_mul(rh as usize)
                .and_then(|p| p.checked_mul(4))
                .unwrap_or(usize::MAX);
            let _backdrop_res = self.try_reserve_evicting(backdrop_bytes)?;
            let Some(mut backdrop) = target.clone_rect(rect) else {
                continue;
            };
            self.run_with_image_eviction_retry(|budget| {
                paint::gaussian_blur_pixmap(&mut backdrop, sigma, budget)
            })?;

            let (mut shape_mask, _mask_res) = self.alloc_mask_evicting(rw, rh)?;
            let local_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
            shape_mask.fill_path(&path, fill_rule, true, local_ts);

            let dst_stride = cw as usize;
            let src_stride = rw as usize;
            let mask_data = shape_mask.data();
            let clip_data = clip_mask.and_then(|m| {
                if m.width() == cw && m.height() == ch {
                    Some(m.data())
                } else {
                    None
                }
            });
            let src_pixels = backdrop.pixels();
            let dst_pixels = target.pixels_mut();

            for ly in 0..rh as usize {
                let dy = min_y as usize + ly;
                let dst_row = dy * dst_stride;
                let src_row = ly * src_stride;
                for lx in 0..rw as usize {
                    let mut cov = mask_data[src_row + lx];
                    if cov == 0 {
                        continue;
                    }
                    let dx = min_x as usize + lx;
                    let dst_idx = dst_row + dx;
                    if let Some(cd) = clip_data {
                        cov = ((u16::from(cov) * u16::from(cd[dst_idx]) + 127) / 255) as u8;
                        if cov == 0 {
                            continue;
                        }
                    }
                    let t = (f32::from(cov) / 255.0) * opacity;
                    let sp = src_pixels[src_row + lx];
                    let dp = dst_pixels[dst_idx];
                    let lerp_u8 = |d: u8, s: u8| -> u8 {
                        (f32::from(d) * (1.0 - t) + f32::from(s) * t)
                            .round()
                            .clamp(0.0, 255.0) as u8
                    };
                    let na = lerp_u8(dp.alpha(), sp.alpha());
                    let nr = lerp_u8(dp.red(), sp.red()).min(na);
                    let ng = lerp_u8(dp.green(), sp.green()).min(na);
                    let nb = lerp_u8(dp.blue(), sp.blue()).min(na);
                    dst_pixels[dst_idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                        .unwrap_or(PremultipliedColorU8::TRANSPARENT);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_text(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        text: &TextData,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let max_w = (w > 0.0).then_some(w);
        let max_h = (h > 0.0).then_some(h);
        let shaped = if let Some(cs) = self.rasterizer.cosmic_shaper {
            match cs.shape_text_with_budget(text, max_w, max_h, &self.budget) {
                Ok(s) => s,
                Err(DesignError::LimitExceeded { .. }) if !self.decoded_images.is_empty() => {
                    self.evict_decoded_images_until(usize::MAX, None, None);
                    cs.shape_text_with_budget(text, max_w, max_h, &self.budget)?
                }
                Err(err) => return Err(err),
            }
        } else {
            self.rasterizer.shaper.shape_text(text, max_w, max_h)?
        };
        let _shaped_res = if shaped.budget_guard.is_empty() {
            let bytes = estimate_shaped_text_bytes(&shaped);
            if bytes > 0 {
                Some(self.try_reserve_evicting(bytes)?)
            } else {
                None
            }
        } else {
            None
        };
        let _ = self.render_shaped_text(target, node, Some(text), &shaped, world_ts, clip_mask)?;
        Ok(())
    }

    fn render_shaped_text(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        text: Option<&TextData>,
        shaped: &ShapedText,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<bool> {
        let default_color = text
            .map(|t| resolve_default_text_color(node, t))
            .or_else(|| first_solid_fill_color(node))
            .unwrap_or_default();
        let mut drew_any_outline = false;
        let prepared_opt = self.rasterizer.prepared;

        for run in &shaped.runs {
            if run.glyphs.is_empty() || run.font_size <= 0.0 {
                continue;
            }
            let face_data: &FontFaceData = if let Some(prepared) = prepared_opt
                && let Some(prepared_face) = prepared.font_faces.get(&run.face_id)
            {
                if prepared.budget_guard.is_empty()
                    && !self.prepared_font_reservations.contains_key(&run.face_id)
                {
                    let res = self.try_reserve_evicting(prepared_face.bytes.len())?;
                    self.prepared_font_reservations
                        .insert(run.face_id.clone(), res);
                }
                prepared_face
            } else {
                if !self.ensure_font_retained(&run.face_id)? {
                    continue;
                }
                let Some((retained, _)) = self.retained_fonts.get(&run.face_id) else {
                    continue;
                };
                retained
            };
            let face_bytes = face_data.bytes.as_slice();
            let face_index = if face_data.face_index != 0 {
                face_data.face_index
            } else {
                run.face_index
            };
            let Ok(font_ref) = FontRef::from_index(face_bytes, face_index) else {
                continue;
            };
            let location = font_ref.axes().location([
                (Tag::new(b"wght"), f32::from(run.font_weight)),
                (Tag::new(b"opsz"), run.font_size),
            ]);
            let outlines = font_ref.outline_glyphs();
            let size = SkrifaSize::new(run.font_size);

            for glyph in &run.glyphs {
                let run_style = text.and_then(|t| run_style_for_cluster(t, glyph.cluster as usize));
                let glyph_color = run_style.and_then(|s| s.color).unwrap_or(default_color);
                if let Some(outline_glyph) = outlines.get(GlyphId::from(glyph.glyph_id)) {
                    let mut pen = TinySkiaOutlinePen {
                        builder: PathBuilder::new(),
                        origin_x: glyph.x,
                        origin_y: glyph.y,
                    };
                    if outline_glyph
                        .draw(DrawSettings::unhinted(size, &location), &mut pen)
                        .is_ok()
                        && let Some(glyph_path) = pen.builder.finish()
                    {
                        let skia_paint = SkiaPaint {
                            shader: Shader::SolidColor(paint::color_to_skia(glyph_color, 1.0)),
                            blend_mode: SkiaBlendMode::SourceOver,
                            anti_alias: true,
                            ..SkiaPaint::default()
                        };
                        target.fill_path(
                            &glyph_path,
                            &skia_paint,
                            FillRule::Winding,
                            world_ts,
                            clip_mask,
                        );
                        drew_any_outline = true;
                    }
                }

                let deco = run_style.map_or_else(
                    || text.map_or(TextDecoration::None, |t| t.default_style.decoration),
                    |s| s.decoration,
                );
                if deco != TextDecoration::None && glyph.x_advance > 0.0 {
                    let thickness = (run.font_size * 0.075).max(1.0);
                    let deco_y = match deco {
                        TextDecoration::Underline => glyph.y + (run.font_size * 0.12).max(1.0),
                        TextDecoration::Strikethrough => glyph.y - run.font_size * 0.30,
                        TextDecoration::None => glyph.y,
                    };
                    if let Some(rect) = Rect::from_xywh(glyph.x, deco_y, glyph.x_advance, thickness)
                    {
                        let skia_paint = SkiaPaint {
                            shader: Shader::SolidColor(paint::color_to_skia(glyph_color, 1.0)),
                            blend_mode: SkiaBlendMode::SourceOver,
                            anti_alias: true,
                            ..SkiaPaint::default()
                        };
                        target.fill_rect(rect, &skia_paint, world_ts, clip_mask);
                    }
                }
            }
        }
        Ok(drew_any_outline)
    }

    fn render_preserved_text_path_glyphs(
        &self,
        target: &mut Pixmap,
        node: &NodeRecord,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<bool> {
        let Some(preserved) = self.rasterizer.doc.preserved.as_ref() else {
            return Ok(false);
        };
        let Some(guid) = node
            .wire_guid
            .or_else(|| preserved.source_to_wire.get(&node.id).copied())
        else {
            return Ok(false);
        };
        let Some(snap) = preserved.derived_text.get(&guid) else {
            return Ok(false);
        };
        let default_color = node
            .text
            .as_ref()
            .map(|t| resolve_default_text_color(node, t))
            .or_else(|| first_solid_fill_color(node))
            .unwrap_or_default();

        let mut drawn = 0_usize;
        if let Some(glyphs) = snap
            .raw_json
            .get("glyphs")
            .and_then(serde_json::Value::as_array)
        {
            for glyph_val in glyphs {
                let Some(blob_idx) = glyph_val
                    .get("commandsBlob")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                else {
                    continue;
                };
                let Some(raw_blob) = preserved.blobs.get(&blob_idx) else {
                    continue;
                };
                let Ok(raw_bytes) =
                    base64::engine::general_purpose::STANDARD.decode(&raw_blob.bytes_b64)
                else {
                    continue;
                };
                let Some(path) = decode_glyph_blob_path(&raw_bytes) else {
                    continue;
                };

                let pos_obj = glyph_val.get("position");
                let has_pos = pos_obj.is_some();
                let px = pos_obj
                    .and_then(|p| p.get("x"))
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);
                let py = pos_obj
                    .and_then(|p| p.get("y"))
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);
                let rot_rad = glyph_val
                    .get("rotation")
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);
                let font_size = glyph_val
                    .get("fontSize")
                    .and_then(serde_json::Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);

                let b = path.bounds();
                let max_abs = b
                    .left()
                    .abs()
                    .max(b.right().abs())
                    .max(b.top().abs())
                    .max(b.bottom().abs());
                let mut glyph_ts = Transform::from_translate(
                    if px.is_finite() { px } else { 0.0 },
                    if py.is_finite() { py } else { 0.0 },
                );
                if rot_rad.is_finite() && rot_rad.abs() > 1e-5 {
                    glyph_ts = glyph_ts.pre_rotate(rot_rad.to_degrees());
                }
                if has_pos && font_size.is_finite() && font_size > 0.0 && max_abs <= 4.0 {
                    glyph_ts = glyph_ts.pre_scale(font_size, font_size);
                }

                let glyph_color = glyph_val
                    .get("firstCharacter")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|fc| {
                        let text = node.text.as_ref()?;
                        let byte_idx = utf16_offset_to_utf8(&text.content, fc as usize);
                        run_style_for_cluster(text, byte_idx).and_then(|s| s.color)
                    })
                    .unwrap_or(default_color);

                let skia_paint = SkiaPaint {
                    shader: Shader::SolidColor(paint::color_to_skia(glyph_color, 1.0)),
                    blend_mode: SkiaBlendMode::SourceOver,
                    anti_alias: true,
                    ..SkiaPaint::default()
                };
                target.fill_path(
                    &path,
                    &skia_paint,
                    FillRule::Winding,
                    world_ts.pre_concat(glyph_ts),
                    clip_mask,
                );
                drawn += 1;
            }
        }

        if drawn == 0 {
            for &blob_idx in &snap.glyph_blobs {
                let Some(raw_blob) = preserved.blobs.get(&blob_idx) else {
                    continue;
                };
                let Ok(raw_bytes) =
                    base64::engine::general_purpose::STANDARD.decode(&raw_blob.bytes_b64)
                else {
                    continue;
                };
                let Some(path) = decode_glyph_blob_path(&raw_bytes) else {
                    continue;
                };
                let skia_paint = SkiaPaint {
                    shader: Shader::SolidColor(paint::color_to_skia(default_color, 1.0)),
                    blend_mode: SkiaBlendMode::SourceOver,
                    anti_alias: true,
                    ..SkiaPaint::default()
                };
                target.fill_path(&path, &skia_paint, FillRule::Winding, world_ts, clip_mask);
                drawn += 1;
            }
        }

        Ok(drawn > 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_prepared_text_glyphs(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<bool> {
        let Some(prepared) = self.rasterizer.prepared else {
            return Ok(false);
        };
        if !self.is_saved_text_glyphs_valid(occ_id, source_id, node) {
            return Ok(false);
        }
        let direct_occ = OccurrenceId::new(node.id.as_str());
        let source_occ = node.source_id.as_ref().map(OccurrenceId::from_source);
        let geom = prepared
            .geometries
            .get(occ_id)
            .filter(|g| g.node_id == *occ_id)
            .or_else(|| {
                prepared
                    .geometries
                    .get(&direct_occ)
                    .filter(|g| g.node_id == *occ_id || g.node_id == direct_occ)
            })
            .or_else(|| {
                source_occ.as_ref().and_then(|so| {
                    prepared
                        .geometries
                        .get(so)
                        .filter(|g| g.node_id == *occ_id || g.node_id == *so)
                })
            });
        let Some(geom) = geom else {
            return Ok(false);
        };
        if node.kind == NodeKind::Text
            && ((geom.layout.width - w).abs() > 1e-2 || (geom.layout.height - h).abs() > 1e-2)
        {
            return Ok(false);
        }
        let Some(shaped) = geom.derived_text.as_ref() else {
            return Ok(false);
        };
        if shaped.runs.is_empty() || !shaped.runs.iter().any(|r| !r.glyphs.is_empty()) {
            return Ok(false);
        }
        if node.kind == NodeKind::Text
            && let Some(text) = &node.text
            && text.runs.is_empty()
            && shaped.runs.first().is_some_and(|r| {
                (r.font_size - text.default_style.font_size).abs() > 1e-3
                    || !r
                        .font_family
                        .eq_ignore_ascii_case(&text.default_style.font.family)
                    || r.font_weight != text.default_style.font.weight
                    || r.font_italic != text.default_style.font.italic
            })
        {
            return Ok(false);
        }
        let _derived_res = if prepared.budget_guard.is_empty() && shaped.budget_guard.is_empty() {
            let bytes = estimate_shaped_text_bytes(shaped);
            if bytes > 0 {
                Some(self.try_reserve_evicting(bytes)?)
            } else {
                None
            }
        } else {
            None
        };
        self.render_shaped_text(
            target,
            node,
            node.text.as_ref(),
            shaped,
            world_ts,
            clip_mask,
        )
    }

    fn render_icon(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let Some(name) = node.icon_name.as_deref() else {
            return Ok(());
        };
        let Some(raw_svg) = self.rasterizer.icons.resolve_svg(name) else {
            return Ok(());
        };
        let tint = first_solid_fill_color(node).unwrap_or_default();
        let tinted = tint_svg_current_color(raw_svg, tint);
        let usvg_opts = usvg::Options::default();
        let Ok(tree) = usvg::Tree::from_str(&tinted, &usvg_opts) else {
            return Ok(());
        };
        let svg_size = tree.size();
        if svg_size.width() <= 0.0 || svg_size.height() <= 0.0 {
            return Ok(());
        }

        let scale_to_box = Transform::from_scale(
            w.max(1.0) / svg_size.width(),
            h.max(1.0) / svg_size.height(),
        );
        let full_ts = world_ts.pre_concat(scale_to_box);

        if clip_mask.is_none() {
            resvg::render(&tree, full_ts, &mut target.as_mut());
            return Ok(());
        }

        let (mut scratch, _res) = self.alloc_pixmap_evicting(target.width(), target.height())?;
        resvg::render(&tree, full_ts, &mut scratch.as_mut());
        let pp = PixmapPaint {
            opacity: 1.0,
            blend_mode: SkiaBlendMode::SourceOver,
            quality: FilterQuality::Nearest,
        };
        target.draw_pixmap(
            0,
            0,
            scratch.as_ref(),
            &pp,
            Transform::identity(),
            clip_mask,
        );
        Ok(())
    }
}

struct TinySkiaOutlinePen {
    builder: PathBuilder,
    origin_x: f32,
    origin_y: f32,
}

impl OutlinePen for TinySkiaOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.builder.move_to(self.origin_x + x, self.origin_y - y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(self.origin_x + x, self.origin_y - y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.builder.quad_to(
            self.origin_x + cx0,
            self.origin_y - cy0,
            self.origin_x + x,
            self.origin_y - y,
        );
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.builder.cubic_to(
            self.origin_x + cx0,
            self.origin_y - cy0,
            self.origin_x + cx1,
            self.origin_y - cy1,
            self.origin_x + x,
            self.origin_y - y,
        );
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

fn tint_alpha_mask_into_pixmap(mask: &Mask, color: ColorRgba, out: &mut Pixmap) {
    let r = color.r.clamp(0.0, 1.0);
    let g = color.g.clamp(0.0, 1.0);
    let b = color.b.clamp(0.0, 1.0);
    let ca = color.a.clamp(0.0, 1.0);
    for (dst, &ma) in out.pixels_mut().iter_mut().zip(mask.data().iter()) {
        if ma == 0 {
            *dst = PremultipliedColorU8::TRANSPARENT;
            continue;
        }
        let eff_a = (f32::from(ma) / 255.0) * ca;
        let a_u8 = (eff_a * 255.0).round().clamp(0.0, 255.0) as u8;
        let r_u8 = (r * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        let g_u8 = (g * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        let b_u8 = (b * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        *dst = PremultipliedColorU8::from_rgba(r_u8, g_u8, b_u8, a_u8)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
}

fn composite_effect_pixmap(
    target: &mut Pixmap,
    effect_pix: &Pixmap,
    x: i32,
    y: i32,
    blend_mode: BlendMode,
    clip_mask: Option<&Mask>,
) {
    if paint::is_custom_blend_mode(blend_mode) {
        paint::composite_custom_blend(target, effect_pix, x, y, 1.0, blend_mode, clip_mask);
    } else {
        let pp = PixmapPaint {
            opacity: 1.0,
            blend_mode: paint::map_blend_mode(blend_mode),
            quality: FilterQuality::Nearest,
        };
        target.draw_pixmap(
            x,
            y,
            effect_pix.as_ref(),
            &pp,
            Transform::identity(),
            clip_mask,
        );
    }
}

const MAX_EFFECT_COORD_I64: i64 = 1_000_000;

fn scaled_effect_i64(value: f32, scale: f32, limit: i64) -> i64 {
    if !value.is_finite() || !scale.is_finite() {
        return 0;
    }
    let lim = limit.max(0) as f64;
    (f64::from(value) * f64::from(scale))
        .round()
        .clamp(-lim, lim) as i64
}

fn clamp_effect_sigma(radius: f32, scale: f32) -> f32 {
    if !radius.is_finite() || !scale.is_finite() || radius <= 0.0 || scale <= 0.0 {
        return 0.0;
    }
    (f64::from(radius) * f64::from(scale) * 0.5).clamp(0.0, 4096.0) as f32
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

fn paint_image_asset_hash(paint: &Paint) -> Option<&str> {
    match &paint.kind {
        PaintKind::Image { asset_hash, .. } => Some(asset_hash.as_str()),
        PaintKind::Video {
            poster_hash: Some(hash),
            ..
        } => Some(hash.as_str()),
        _ => None,
    }
}

fn emit_unsupported_paint_diagnostic(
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

fn collect_node_paint_diagnostics(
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

fn estimate_shaped_text_bytes(shaped: &ShapedText) -> usize {
    let mut bytes = shaped
        .runs
        .len()
        .saturating_mul(std::mem::size_of::<ShapedGlyphRun>());
    for run in &shaped.runs {
        bytes = bytes
            .saturating_add(run.font_family.len())
            .saturating_add(run.face_id.len())
            .saturating_add(run.text.len())
            .saturating_add(
                run.glyphs
                    .len()
                    .saturating_mul(std::mem::size_of::<PositionedGlyph>()),
            );
    }
    bytes
}

fn source_over_premul(fg: PremultipliedColorU8, bg: PremultipliedColorU8) -> PremultipliedColorU8 {
    let fa = fg.alpha();
    if fa == 255 {
        return fg;
    }
    if fa == 0 {
        return bg;
    }
    let inv_a = 1.0 - f32::from(fa) / 255.0;
    let na = (f32::from(fa) + f32::from(bg.alpha()) * inv_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    let nr = (f32::from(fg.red()) + f32::from(bg.red()) * inv_a)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let ng = (f32::from(fg.green()) + f32::from(bg.green()) * inv_a)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let nb = (f32::from(fg.blue()) + f32::from(bg.blue()) * inv_a)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    PremultipliedColorU8::from_rgba(nr, ng, nb, na).unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

fn skia_to_transform2d(t: Transform) -> Transform2D {
    Transform2D {
        m00: t.sx,
        m01: t.kx,
        m02: t.tx,
        m10: t.ky,
        m11: t.sy,
        m12: t.ty,
    }
}

fn derive_local_origin_2d(
    abs_x: f32,
    abs_y: f32,
    has_layout_box: bool,
    parent_world_ts: Option<Transform2D>,
    parent_origin: Option<(f32, f32)>,
) -> (f32, f32) {
    let Some((px, py)) = parent_origin else {
        return (abs_x, abs_y);
    };
    if has_layout_box
        && let Some(p_ts) = parent_world_ts
        && let Some(inv) = transform2d_to_skia(p_ts).invert()
    {
        let mut pt = Point::from_xy(abs_x, abs_y);
        inv.map_point(&mut pt);
        if pt.x.is_finite() && pt.y.is_finite() {
            return (pt.x, pt.y);
        }
    }
    (abs_x - px, abs_y - py)
}

fn subtree_has_unbounded_ink(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    visited: &mut BTreeSet<OccurrenceId>,
) -> bool {
    if !visited.insert(occ.occ_id.clone()) {
        return false;
    }
    let node = occ.node.as_ref();
    if !node.visible || node.opacity <= 0.0 {
        visited.remove(&occ.occ_id);
        return false;
    }
    let (_, _, w, h) = resolve_occurrence_box(resolved, &occ.occ_id, node, None);
    let unbounded_self = match node.kind {
        NodeKind::Text => w <= 0.0 || h <= 0.0,
        NodeKind::TextPath => true,
        NodeKind::Vector => node
            .vector
            .as_ref()
            .and_then(|v| build_vector_path(&v.path_commands))
            .is_some_and(|p| {
                let b = p.bounds();
                b.left() < 0.0 || b.top() < 0.0 || b.right() > w || b.bottom() > h
            }),
        _ => false,
    };
    if unbounded_self {
        visited.remove(&occ.occ_id);
        return true;
    }
    if !node.clips_content {
        for (child_occ, child_src) in &occ.children {
            if let Some(child_resolved) = resolve_occurrence(doc, resolved, child_occ, child_src)
                && subtree_has_unbounded_ink(doc, resolved, &child_resolved, visited)
            {
                visited.remove(&occ.occ_id);
                return true;
            }
        }
    }
    visited.remove(&occ.occ_id);
    false
}

fn mask_nonzero_bounds(mask: &Mask) -> Option<(i32, i32, i32, i32)> {
    let w = mask.width() as usize;
    let h = mask.height() as usize;
    let data = mask.data();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    let mut found = false;
    for y in 0..h {
        let row = &data[y * w..(y + 1) * w];
        for (x, &a) in row.iter().enumerate() {
            if a != 0 {
                if !found {
                    min_x = x;
                    max_x = x;
                    min_y = y;
                    max_y = y;
                    found = true;
                } else {
                    if x < min_x {
                        min_x = x;
                    }
                    if x > max_x {
                        max_x = x;
                    }
                    if y > max_y {
                        max_y = y;
                    }
                }
            }
        }
    }
    if !found {
        return None;
    }
    Some((
        min_x as i32,
        min_y as i32,
        (max_x + 1) as i32,
        (max_y + 1) as i32,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_boolean_paint_rect_path(
    world_ts: Transform,
    w: f32,
    h: f32,
    raw_bounds: (i32, i32, i32, i32),
    cw: u32,
    ch: u32,
    max_stroke_weight: f32,
    scale: f32,
) -> Option<Path> {
    let pad_local = max_stroke_weight.max(0.0);
    let mut min_x = -pad_local;
    let mut min_y = -pad_local;
    let mut max_x = w.max(1.0) + pad_local;
    let mut max_y = h.max(1.0) + pad_local;

    if let Some(inv) = world_ts.invert() {
        let max_pad = f64::from(cw.max(ch)) + 2.0;
        let pad_px = if max_stroke_weight.is_finite() && scale.is_finite() {
            (f64::from(max_stroke_weight.max(0.0)) * f64::from(scale.max(0.0)))
                .ceil()
                .clamp(0.0, max_pad) as f32
                + 2.0
        } else {
            2.0
        };
        let cx0 = (raw_bounds.0 as f32 - pad_px).max(0.0);
        let cy0 = (raw_bounds.1 as f32 - pad_px).max(0.0);
        let cx1 = (raw_bounds.2 as f32 + pad_px).min(cw as f32);
        let cy1 = (raw_bounds.3 as f32 + pad_px).min(ch as f32);
        let corners = [
            Point::from_xy(cx0, cy0),
            Point::from_xy(cx1, cy0),
            Point::from_xy(cx1, cy1),
            Point::from_xy(cx0, cy1),
        ];
        for mut pt in corners {
            inv.map_point(&mut pt);
            if pt.x.is_finite() && pt.y.is_finite() {
                min_x = min_x.min(pt.x);
                min_y = min_y.min(pt.y);
                max_x = max_x.max(pt.x);
                max_y = max_y.max(pt.y);
            }
        }
    }

    Rect::from_xywh(
        min_x,
        min_y,
        (max_x - min_x).max(1.0),
        (max_y - min_y).max(1.0),
    )
    .map(PathBuilder::from_rect)
}

fn intersect_mask_in_place(dst: &mut Mask, other: &Mask) {
    if dst.width() != other.width() || dst.height() != other.height() {
        return;
    }
    for (a, &b) in dst.data_mut().iter_mut().zip(other.data().iter()) {
        *a = ((u16::from(*a) * u16::from(b) + 127) / 255) as u8;
    }
}

fn lerp_premul_pixel(
    dst: PremultipliedColorU8,
    src: PremultipliedColorU8,
    alpha: f32,
) -> PremultipliedColorU8 {
    if (alpha - 1.0).abs() <= 1e-5 {
        return src;
    }
    let inv = 1.0 - alpha;
    let na = (f32::from(dst.alpha()) * inv + f32::from(src.alpha()) * alpha)
        .round()
        .clamp(0.0, 255.0) as u8;
    let nr = (f32::from(dst.red()) * inv + f32::from(src.red()) * alpha)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let ng = (f32::from(dst.green()) * inv + f32::from(src.green()) * alpha)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    let nb = (f32::from(dst.blue()) * inv + f32::from(src.blue()) * alpha)
        .round()
        .clamp(0.0, f32::from(na)) as u8;
    PremultipliedColorU8::from_rgba(nr, ng, nb, na).unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

pub(crate) fn is_active_sibling_mask(node: &NodeRecord) -> bool {
    node.visible && node.is_mask
}

pub(crate) fn is_identity_transform2d(t: Transform2D) -> bool {
    (t.m00 - 1.0).abs() <= 1e-4
        && t.m01.abs() <= 1e-4
        && t.m02.abs() <= 1e-4
        && t.m10.abs() <= 1e-4
        && (t.m11 - 1.0).abs() <= 1e-4
        && t.m12.abs() <= 1e-4
}

pub(crate) fn fill_rule_from_str(rule: &str) -> FillRule {
    if rule.eq_ignore_ascii_case("evenodd") || rule.eq_ignore_ascii_case("odd") {
        FillRule::EvenOdd
    } else {
        FillRule::Winding
    }
}

pub(crate) fn resolve_fill_rule(node: &NodeRecord) -> FillRule {
    if let Some(rule) = node.vector.as_ref().and_then(|v| v.winding_rule.as_deref()) {
        return fill_rule_from_str(rule);
    }
    FillRule::Winding
}

fn first_solid_fill_color(node: &NodeRecord) -> Option<ColorRgba> {
    for fill in &node.fills {
        if !fill.visible {
            continue;
        }
        if let PaintKind::Solid { color, .. } = fill.kind {
            let mut c = color;
            c.a = (c.a * fill.opacity).clamp(0.0, 1.0);
            return Some(c);
        }
    }
    None
}

fn has_text_altering_binding_for_key(resolved: &ResolvedView, key: &OccurrenceId) -> bool {
    if let Some(props) = resolved.bindings.node_values.get(key)
        && props.keys().any(|k| {
            matches!(
                k.as_str(),
                "text"
                    | "text.content"
                    | "characters"
                    | "text.font_size"
                    | "font_size"
                    | "fontSize"
            )
        })
    {
        return true;
    }
    if let Some(styles) = resolved.bindings.resolved_styles.get(key)
        && styles.iter().any(|(k, s)| {
            matches!(k.as_str(), "text" | "text_style" | "textStyle" | "style")
                || s.text_style.is_some()
        })
    {
        return true;
    }
    false
}

fn has_text_altering_binding(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
    direct_occ: &OccurrenceId,
    source_occ: Option<&OccurrenceId>,
) -> bool {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return false;
    }
    if has_text_altering_binding_for_key(resolved, occ_id)
        || has_text_altering_binding_for_key(resolved, direct_occ)
        || source_occ.is_some_and(|so| has_text_altering_binding_for_key(resolved, so))
    {
        return true;
    }
    if source_id.as_str() != node.id.as_str()
        && has_text_altering_binding_for_key(resolved, &OccurrenceId::new(source_id.as_str()))
    {
        return true;
    }
    if let Some((prefix, _)) = occ_id.as_str().rsplit_once('/') {
        if has_text_altering_binding_for_key(
            resolved,
            &OccurrenceId::new(format!("{prefix}/{}", node.id.as_str())),
        ) {
            return true;
        }
        if source_id.as_str() != node.id.as_str()
            && has_text_altering_binding_for_key(
                resolved,
                &OccurrenceId::new(format!("{prefix}/{}", source_id.as_str())),
            )
        {
            return true;
        }
        if let Some(src_id) = &node.source_id
            && has_text_altering_binding_for_key(
                resolved,
                &OccurrenceId::new(format!("{prefix}/{}", src_id.as_str())),
            )
        {
            return true;
        }
    }
    false
}

fn resolve_default_text_color(node: &NodeRecord, text: &TextData) -> ColorRgba {
    text.default_style
        .color
        .or_else(|| first_solid_fill_color(node))
        .unwrap_or_default()
}

fn run_style_for_cluster(text: &TextData, cluster: usize) -> Option<&TextStyle> {
    text.runs
        .iter()
        .rfind(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}

pub(crate) fn tint_svg_current_color(svg: &str, color: ColorRgba) -> String {
    let hex = color.to_hex_string();
    svg.replace("currentColor", &hex)
}

pub(crate) fn transform2d_to_skia(t: Transform2D) -> Transform {
    Transform::from_row(t.m00, t.m10, t.m01, t.m11, t.m02, t.m12)
}

fn utf16_offset_to_utf8(s: &str, u16_offset: usize) -> usize {
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= u16_offset {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

fn decode_glyph_blob_path(raw: &[u8]) -> Option<Path> {
    if raw.is_empty() {
        return None;
    }
    let mut pos = 0_usize;
    let mut pb = PathBuilder::new();
    let mut valid_binary = true;
    let read_f32 = |buf: &[u8], off: &mut usize| -> Option<f32> {
        let slice = buf.get(*off..(*off + 4))?;
        *off += 4;
        let v = f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
        v.is_finite().then_some(v)
    };
    while pos < raw.len() {
        let cmd = raw[pos];
        pos += 1;
        match cmd {
            0 => pb.close(),
            1 => {
                let (Some(x), Some(y)) = (read_f32(raw, &mut pos), read_f32(raw, &mut pos)) else {
                    valid_binary = false;
                    break;
                };
                pb.move_to(x, y);
            }
            2 => {
                let (Some(x), Some(y)) = (read_f32(raw, &mut pos), read_f32(raw, &mut pos)) else {
                    valid_binary = false;
                    break;
                };
                pb.line_to(x, y);
            }
            3 => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                ) else {
                    valid_binary = false;
                    break;
                };
                pb.quad_to(x1, y1, x, y);
            }
            4 => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                    read_f32(raw, &mut pos),
                ) else {
                    valid_binary = false;
                    break;
                };
                pb.cubic_to(x1, y1, x2, y2, x, y);
            }
            _ => {
                valid_binary = false;
                break;
            }
        }
    }
    if valid_binary {
        return pb.finish();
    }
    let svg_str = std::str::from_utf8(raw).ok()?;
    build_vector_path(&[svg_str.to_owned()])
}

pub(crate) fn build_node_local_transform(
    local_x: f32,
    local_y: f32,
    w: f32,
    h: f32,
    node: &NodeRecord,
) -> Transform {
    let raw = node.transform;
    let has_linear_matrix = (raw.m00 - 1.0).abs() > 1e-4
        || raw.m01.abs() > 1e-4
        || raw.m10.abs() > 1e-4
        || (raw.m11 - 1.0).abs() > 1e-4;
    let mut ts = if has_linear_matrix {
        Transform::from_row(raw.m00, raw.m10, raw.m01, raw.m11, local_x, local_y)
    } else {
        Transform::from_translate(local_x, local_y)
    };
    if node.rotation.abs() > 1e-4 {
        ts = ts.pre_rotate_at(node.rotation, w * 0.5, h * 0.5);
    }
    if node.flip_x || node.flip_y {
        let sx = if node.flip_x { -1.0 } else { 1.0 };
        let sy = if node.flip_y { -1.0 } else { 1.0 };
        let tx = if node.flip_x { w } else { 0.0 };
        let ty = if node.flip_y { h } else { 0.0 };
        ts = ts.pre_concat(Transform::from_row(sx, 0.0, 0.0, sy, tx, ty));
    }
    ts
}

fn lookup_layout_box(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
) -> Option<LayoutBox> {
    resolved
        .layout
        .get(occ_id)
        .or_else(|| resolved.layout.get(&OccurrenceId::new(node.id.as_str())))
        .or_else(|| {
            node.source_id
                .as_ref()
                .and_then(|src| resolved.layout.get(&OccurrenceId::from_source(src)))
        })
        .copied()
}

pub(crate) fn resolve_occurrence_box(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    parent_origin: Option<(f32, f32)>,
) -> (f32, f32, f32, f32) {
    if let Some(lb) = lookup_layout_box(resolved, occ_id, node) {
        return (
            if lb.x.is_finite() { lb.x } else { 0.0 },
            if lb.y.is_finite() { lb.y } else { 0.0 },
            if lb.width.is_finite() {
                lb.width.max(0.0)
            } else {
                0.0
            },
            if lb.height.is_finite() {
                lb.height.max(0.0)
            } else {
                0.0
            },
        );
    }
    let (px, py) = parent_origin.unwrap_or((0.0, 0.0));
    (
        px + node.transform.m02,
        py + node.transform.m12,
        node.width.max(0.0),
        node.height.max(0.0),
    )
}

pub(crate) struct StandaloneTarget<'a> {
    pub occ: ResolvedOccurrence<'a>,
    pub root_world_ts: Transform2D,
    pub parent_origin: Option<(f32, f32)>,
    pub crop_bounds: (f32, f32, f32, f32),
}

fn collect_node_ancestor_path(doc: &AkDesignDocument, node_id: &NodeId) -> Vec<NodeId> {
    let mut path = vec![node_id.clone()];
    let mut visited = BTreeSet::new();
    visited.insert(node_id.clone());
    let mut cur_id = node_id.clone();
    loop {
        let explicit_parent = doc
            .nodes
            .get(&cur_id)
            .and_then(|n| n.parent.clone())
            .filter(|pid| doc.nodes.contains_key(pid));
        let parent_id = explicit_parent.or_else(|| {
            doc.nodes
                .values()
                .find(|p| p.children.contains(&cur_id))
                .map(|p| p.id.clone())
        });
        let Some(pid) = parent_id else {
            break;
        };
        if !visited.insert(pid.clone()) {
            break;
        }
        if let Some(pnode) = doc.nodes.get(&pid)
            && matches!(pnode.kind, NodeKind::Document | NodeKind::Canvas)
        {
            break;
        }
        path.push(pid.clone());
        cur_id = pid;
    }
    path.reverse();
    path
}

struct StandaloneStep<'a> {
    occ: ResolvedOccurrence<'a>,
    world_ts: Transform2D,
    abs_origin: (f32, f32),
    width: f32,
    height: f32,
}

fn step_standalone_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    cur_world_ts: Transform2D,
    cur_abs: (f32, f32),
    next_occ_id: &OccurrenceId,
    next_src_id: &NodeId,
) -> Option<StandaloneStep<'a>> {
    let next = resolve_occurrence(doc, resolved, next_occ_id, next_src_id)?;
    let (nx, ny, nw, nh) =
        resolve_occurrence_box(resolved, &next.occ_id, &next.node, Some(cur_abs));
    let has_layout_box = lookup_layout_box(resolved, &next.occ_id, &next.node).is_some();
    let (local_x, local_y) =
        derive_local_origin_2d(nx, ny, has_layout_box, Some(cur_world_ts), Some(cur_abs));
    let next_world_ts = resolved
        .world_transforms
        .get(&next.occ_id)
        .copied()
        .unwrap_or_else(|| {
            compose_transform2d(
                cur_world_ts,
                build_local_transform2d(local_x, local_y, nw, nh, &next.node),
            )
        });
    Some(StandaloneStep {
        occ: next,
        world_ts: next_world_ts,
        abs_origin: (nx, ny),
        width: nw,
        height: nh,
    })
}

fn resolve_standalone_from_node_path<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    path: &[NodeId],
) -> Option<StandaloneTarget<'a>> {
    let top_id = path.first()?;
    let mut cur = resolve_root_occurrence(doc, resolved, top_id)?;
    let (mut cur_abs_x, mut cur_abs_y, mut cur_w, mut cur_h) =
        resolve_occurrence_box(resolved, &cur.occ_id, &cur.node, None);
    let mut cur_world_ts = resolved
        .world_transforms
        .get(&cur.occ_id)
        .copied()
        .unwrap_or_else(|| build_local_transform2d(cur_abs_x, cur_abs_y, cur_w, cur_h, &cur.node));
    let mut parent_origin: Option<(f32, f32)> = None;

    for step_id in &path[1..] {
        let (next_occ_id, next_src_id) = cur
            .children
            .iter()
            .find(|(_, src)| src == step_id)
            .cloned()
            .unwrap_or_else(|| (cur.occ_id.child(step_id.as_str()), step_id.clone()));
        let p_origin = (cur_abs_x, cur_abs_y);
        let step = step_standalone_occurrence(
            doc,
            resolved,
            cur_world_ts,
            p_origin,
            &next_occ_id,
            &next_src_id,
        )?;
        parent_origin = Some(p_origin);
        cur_world_ts = step.world_ts;
        cur_abs_x = step.abs_origin.0;
        cur_abs_y = step.abs_origin.1;
        cur_w = step.width;
        cur_h = step.height;
        cur = step.occ;
    }

    let crop_bounds = compute_crop_bounds_from_world_ts(
        doc,
        resolved,
        &cur,
        cur_world_ts,
        (cur_abs_x, cur_abs_y),
        cur_w,
        cur_h,
    );
    Some(StandaloneTarget {
        occ: cur,
        root_world_ts: cur_world_ts,
        parent_origin,
        crop_bounds,
    })
}

fn resolve_standalone_occurrence_target<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    target_occ: &OccurrenceId,
) -> Option<StandaloneTarget<'a>> {
    if resolved.instances.contains_key(target_occ) {
        let mut occ_chain = vec![target_occ.clone()];
        let mut visited = BTreeSet::new();
        visited.insert(target_occ.clone());
        let mut cursor = target_occ.clone();
        while let Some(parent_occ) = resolved
            .instances
            .get(&cursor)
            .and_then(|inst| inst.parent.clone())
        {
            if !visited.insert(parent_occ.clone()) {
                break;
            }
            occ_chain.push(parent_occ.clone());
            cursor = parent_occ;
        }
        occ_chain.reverse();

        let top_occ = occ_chain.first()?;
        let top_inst = resolved.instances.get(top_occ)?;
        let occ_as_node = NodeId::new(top_occ.as_str());
        let top_doc_id = if doc.nodes.contains_key(&occ_as_node) {
            Some(occ_as_node)
        } else if doc.nodes.contains_key(&top_inst.source_node_id) {
            Some(top_inst.source_node_id.clone())
        } else {
            None
        };
        let top_ancestors = top_doc_id
            .as_ref()
            .map(|doc_id| collect_node_ancestor_path(doc, doc_id))
            .filter(|ancestors| ancestors.len() > 1);

        let (
            mut cur,
            mut cur_world_ts,
            mut cur_abs_x,
            mut cur_abs_y,
            mut cur_w,
            mut cur_h,
            mut parent_origin,
        ) = if let Some(ancestors) = top_ancestors {
            let mut anc = resolve_root_occurrence(doc, resolved, &ancestors[0])?;
            let (mut ax, mut ay, aw, ah) =
                resolve_occurrence_box(resolved, &anc.occ_id, &anc.node, None);
            let mut awt = resolved
                .world_transforms
                .get(&anc.occ_id)
                .copied()
                .unwrap_or_else(|| build_local_transform2d(ax, ay, aw, ah, &anc.node));
            for step_id in &ancestors[1..ancestors.len() - 1] {
                let (next_occ_id, next_src_id) = anc
                    .children
                    .iter()
                    .find(|(_, src)| src == step_id)
                    .cloned()
                    .unwrap_or_else(|| (anc.occ_id.child(step_id.as_str()), step_id.clone()));
                let step = step_standalone_occurrence(
                    doc,
                    resolved,
                    awt,
                    (ax, ay),
                    &next_occ_id,
                    &next_src_id,
                )?;
                anc = step.occ;
                awt = step.world_ts;
                ax = step.abs_origin.0;
                ay = step.abs_origin.1;
            }
            let p_origin = (ax, ay);
            let top_step = step_standalone_occurrence(
                doc,
                resolved,
                awt,
                p_origin,
                top_occ,
                &top_inst.source_node_id,
            )?;
            (
                top_step.occ,
                top_step.world_ts,
                top_step.abs_origin.0,
                top_step.abs_origin.1,
                top_step.width,
                top_step.height,
                Some(p_origin),
            )
        } else {
            let top_resolved =
                resolve_occurrence(doc, resolved, top_occ, &top_inst.source_node_id)?;
            let (tx, ty, tw, th) =
                resolve_occurrence_box(resolved, &top_resolved.occ_id, &top_resolved.node, None);
            let top_wt = resolved
                .world_transforms
                .get(&top_resolved.occ_id)
                .copied()
                .unwrap_or_else(|| build_local_transform2d(tx, ty, tw, th, &top_resolved.node));
            (top_resolved, top_wt, tx, ty, tw, th, None)
        };

        for step_occ in &occ_chain[1..] {
            let step_src = resolved
                .instances
                .get(step_occ)
                .map(|inst| inst.source_node_id.clone())
                .unwrap_or_else(|| {
                    NodeId::new(
                        step_occ
                            .as_str()
                            .rsplit('/')
                            .next()
                            .unwrap_or(step_occ.as_str()),
                    )
                });
            let p_origin = (cur_abs_x, cur_abs_y);
            let step = step_standalone_occurrence(
                doc,
                resolved,
                cur_world_ts,
                p_origin,
                step_occ,
                &step_src,
            )?;
            parent_origin = Some(p_origin);
            cur_world_ts = step.world_ts;
            cur_abs_x = step.abs_origin.0;
            cur_abs_y = step.abs_origin.1;
            cur_w = step.width;
            cur_h = step.height;
            cur = step.occ;
        }

        let crop_bounds = compute_crop_bounds_from_world_ts(
            doc,
            resolved,
            &cur,
            cur_world_ts,
            (cur_abs_x, cur_abs_y),
            cur_w,
            cur_h,
        );
        return Some(StandaloneTarget {
            occ: cur,
            root_world_ts: cur_world_ts,
            parent_origin,
            crop_bounds,
        });
    }

    if target_occ.as_str().contains('/') {
        let segments: Vec<&str> = target_occ
            .as_str()
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let first_seg = *segments.first()?;
        let first_node_id = {
            let direct = NodeId::new(first_seg);
            if doc.nodes.contains_key(&direct) {
                direct
            } else if let Some(n) = doc.nodes.values().find(|n| {
                n.source_id
                    .as_ref()
                    .is_some_and(|s| s.as_str() == first_seg)
            }) {
                n.id.clone()
            } else if let Some(inst) = resolved.instances.get(&OccurrenceId::new(first_seg)) {
                inst.source_node_id.clone()
            } else {
                direct
            }
        };
        let ancestors = collect_node_ancestor_path(doc, &first_node_id);
        let top_id = ancestors.first()?;
        let mut cur = resolve_root_occurrence(doc, resolved, top_id)?;
        let (mut cur_abs_x, mut cur_abs_y, mut cur_w, mut cur_h) =
            resolve_occurrence_box(resolved, &cur.occ_id, &cur.node, None);
        let mut cur_world_ts = resolved
            .world_transforms
            .get(&cur.occ_id)
            .copied()
            .unwrap_or_else(|| {
                build_local_transform2d(cur_abs_x, cur_abs_y, cur_w, cur_h, &cur.node)
            });
        let mut parent_origin: Option<(f32, f32)> = None;

        for step_id in &ancestors[1..] {
            let (next_occ_id, next_src_id) = cur
                .children
                .iter()
                .find(|(_, src)| src == step_id)
                .cloned()
                .unwrap_or_else(|| (cur.occ_id.child(step_id.as_str()), step_id.clone()));
            let p_origin = (cur_abs_x, cur_abs_y);
            let step = step_standalone_occurrence(
                doc,
                resolved,
                cur_world_ts,
                p_origin,
                &next_occ_id,
                &next_src_id,
            )?;
            parent_origin = Some(p_origin);
            cur_world_ts = step.world_ts;
            cur_abs_x = step.abs_origin.0;
            cur_abs_y = step.abs_origin.1;
            cur_w = step.width;
            cur_h = step.height;
            cur = step.occ;
        }

        for &seg in &segments[1..] {
            let expected_occ = cur.occ_id.child(seg);
            let matched = cur
                .children
                .iter()
                .find(|(c_occ, c_src)| {
                    *c_occ == expected_occ
                        || c_src.as_str() == seg
                        || c_occ.as_str().rsplit('/').next() == Some(seg)
                        || doc
                            .nodes
                            .get(c_src)
                            .and_then(|n| n.source_id.as_ref())
                            .is_some_and(|s| s.as_str() == seg)
                })
                .cloned();
            let (next_occ_id, next_src_id) = if let Some(pair) = matched {
                pair
            } else if resolved.instances.contains_key(&expected_occ)
                || resolved.layout.contains_key(&expected_occ)
                || resolved.world_transforms.contains_key(&expected_occ)
            {
                let src = resolved
                    .instances
                    .get(&expected_occ)
                    .map(|inst| inst.source_node_id.clone())
                    .unwrap_or_else(|| NodeId::new(seg));
                (expected_occ, src)
            } else {
                return None;
            };
            let p_origin = (cur_abs_x, cur_abs_y);
            let step = step_standalone_occurrence(
                doc,
                resolved,
                cur_world_ts,
                p_origin,
                &next_occ_id,
                &next_src_id,
            )?;
            parent_origin = Some(p_origin);
            cur_world_ts = step.world_ts;
            cur_abs_x = step.abs_origin.0;
            cur_abs_y = step.abs_origin.1;
            cur_w = step.width;
            cur_h = step.height;
            cur = step.occ;
        }

        let crop_bounds = compute_crop_bounds_from_world_ts(
            doc,
            resolved,
            &cur,
            cur_world_ts,
            (cur_abs_x, cur_abs_y),
            cur_w,
            cur_h,
        );
        return Some(StandaloneTarget {
            occ: cur,
            root_world_ts: cur_world_ts,
            parent_origin,
            crop_bounds,
        });
    }

    if let Some(node) = doc.nodes.values().find(|n| {
        n.source_id
            .as_ref()
            .is_some_and(|s| s.as_str() == target_occ.as_str())
    }) {
        let path = collect_node_ancestor_path(doc, &node.id);
        return resolve_standalone_from_node_path(doc, resolved, &path);
    }

    None
}

pub(crate) fn resolve_standalone_target<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    node_id: &NodeId,
) -> Option<StandaloneTarget<'a>> {
    if doc.nodes.contains_key(node_id) {
        let path = collect_node_ancestor_path(doc, node_id);
        return resolve_standalone_from_node_path(doc, resolved, &path);
    }
    let target_occ = OccurrenceId::new(node_id.as_str());
    resolve_standalone_occurrence_target(doc, resolved, &target_occ)
}

fn compute_crop_bounds_from_world_ts(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    root_world_ts: Transform2D,
    abs_origin: (f32, f32),
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    let node = occ.node.as_ref();
    if (node.is_artboard && node.clips_content) || !node.visible || node.opacity <= 0.0 {
        let (min_x, min_y, max_x, max_y) = transformed_rect_aabb(root_world_ts, 0.0, 0.0, w, h);
        return (
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
    }
    let mut visited = BTreeSet::new();
    visited.insert(occ.occ_id.clone());
    let mut child_bounds = Vec::new();
    if !node.clips_content {
        for (child_occ, child_src) in &occ.children {
            if let Some(cb) = compute_subtree_render_bounds(
                doc,
                resolved,
                child_occ,
                child_src,
                Some(root_world_ts),
                Some(abs_origin),
                &mut visited,
            ) {
                child_bounds.push(cb);
            }
        }
    }
    compute_transformed_render_bounds(node, root_world_ts, w, h, &child_bounds)
}

pub(crate) fn compute_page_crop_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    page: &PageMeta,
) -> (f32, f32, f32, f32) {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for child_id in &page.root_children {
        let Some(occ) = resolve_root_occurrence(doc, resolved, child_id) else {
            continue;
        };
        if occ.node.visible && occ.node.opacity > 0.0 {
            let (ax, ay, w, h) = resolve_occurrence_box(resolved, &occ.occ_id, &occ.node, None);
            let root_world_ts = resolved
                .world_transforms
                .get(&occ.occ_id)
                .copied()
                .unwrap_or_else(|| build_local_transform2d(ax, ay, w, h, &occ.node));
            let (rx, ry, rw, rh) = compute_crop_bounds_from_world_ts(
                doc,
                resolved,
                &occ,
                root_world_ts,
                (ax, ay),
                w,
                h,
            );
            if rx.is_finite() && ry.is_finite() && rw.is_finite() && rh.is_finite() {
                min_x = min_x.min(rx);
                min_y = min_y.min(ry);
                max_x = max_x.max(rx + rw.max(0.0));
                max_y = max_y.max(ry + rh.max(0.0));
            }
        }
    }

    if min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y {
        (min_x, min_y, max_x - min_x, max_y - min_y)
    } else {
        (0.0, 0.0, 1.0, 1.0)
    }
}

fn compute_subtree_render_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    parent_world_ts: Option<Transform2D>,
    parent_origin: Option<(f32, f32)>,
    visited: &mut BTreeSet<OccurrenceId>,
) -> Option<(f32, f32, f32, f32)> {
    if !visited.insert(occ_id.clone()) {
        return None;
    }
    let Some(occ) = resolve_occurrence(doc, resolved, occ_id, source_id) else {
        visited.remove(occ_id);
        return None;
    };
    let node = occ.node.as_ref();
    if !node.visible || node.opacity <= 0.0 {
        visited.remove(occ_id);
        return None;
    }
    let (abs_x, abs_y, w, h) = resolve_occurrence_box(resolved, &occ.occ_id, node, parent_origin);
    let has_layout_box = lookup_layout_box(resolved, &occ.occ_id, node).is_some();
    let (local_x, local_y) =
        derive_local_origin_2d(abs_x, abs_y, has_layout_box, parent_world_ts, parent_origin);
    let world_ts = if let Some(wt) = resolved.world_transforms.get(&occ.occ_id) {
        *wt
    } else {
        let local_ts = build_local_transform2d(local_x, local_y, w, h, node);
        match parent_world_ts {
            Some(p_ts) => compose_transform2d(p_ts, local_ts),
            None => local_ts,
        }
    };

    let mut child_bounds = Vec::new();
    if !node.clips_content {
        for (child_occ, child_src) in &occ.children {
            if let Some(cb) = compute_subtree_render_bounds(
                doc,
                resolved,
                child_occ,
                child_src,
                Some(world_ts),
                Some((abs_x, abs_y)),
                visited,
            ) {
                child_bounds.push(cb);
            }
        }
    }
    visited.remove(occ_id);
    Some(compute_transformed_render_bounds(
        node,
        world_ts,
        w,
        h,
        &child_bounds,
    ))
}

pub(crate) fn build_node_path(node: &NodeRecord, w: f32, h: f32) -> DesignResult<Option<Path>> {
    match node.kind {
        NodeKind::Document | NodeKind::Canvas | NodeKind::Group => {
            if w > 0.0 && h > 0.0 {
                Ok(Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect))
            } else {
                Ok(None)
            }
        }
        NodeKind::Frame
        | NodeKind::Section
        | NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Image => Ok(build_rounded_rect_path(
            w,
            h,
            node.corner_radii,
            node.corner_smoothing,
        )),
        NodeKind::Ellipse => Ok(build_ellipse_path(w, h, node.ellipse_arc)),
        NodeKind::Line => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, 0.0);
            pb.line_to(w, h);
            Ok(pb.finish())
        }
        NodeKind::Polygon => build_polygon_path(w, h, node.polygon_sides.unwrap_or(3)),
        NodeKind::Star => build_star_path(
            w,
            h,
            node.polygon_sides.unwrap_or(5),
            node.star_inner_radius.unwrap_or(0.382),
        ),
        NodeKind::Vector => Ok(node
            .vector
            .as_ref()
            .and_then(|v| build_vector_path(&v.path_commands))),
        NodeKind::BooleanOperation | NodeKind::Text | NodeKind::TextPath | NodeKind::Icon => {
            Ok(None)
        }
    }
}

pub(crate) fn build_rounded_rect_path(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut tl = radii.top_left.max(0.0);
    let mut tr = radii.top_right.max(0.0);
    let mut br = radii.bottom_right.max(0.0);
    let mut bl = radii.bottom_left.max(0.0);

    if tl <= 1e-4 && tr <= 1e-4 && br <= 1e-4 && bl <= 1e-4 {
        return Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect);
    }

    let mut scale = 1.0_f32;
    if tl + tr > w {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h {
        scale = scale.min(h / (tr + br));
    }
    tl *= scale;
    tr *= scale;
    br *= scale;
    bl *= scale;

    let s = smoothing.clamp(0.0, 1.0);
    let kappa = 0.552_284_8_f32;
    // Squircle smoothing pulls the tangent handle slightly deeper into the corner while extending the shoulder along each edge.
    let ext_factor = 1.0 + s * 0.52;
    let handle_ratio = kappa + s * 0.12;

    let clamp_edge_shoulders = |r1: f32, r2: f32, edge: f32| -> (f32, f32) {
        let mut e1 = r1 * ext_factor;
        let mut e2 = r2 * ext_factor;
        if e1 + e2 > edge {
            let avail = (edge - r1 - r2).max(0.0);
            let extra1 = (e1 - r1).max(0.0);
            let extra2 = (e2 - r2).max(0.0);
            let extra_sum = extra1 + extra2;
            if extra_sum > avail && extra_sum > 0.0 {
                let k = avail / extra_sum;
                e1 = r1 + extra1 * k;
                e2 = r2 + extra2 * k;
            }
            if e1 + e2 > edge && e1 + e2 > 0.0 {
                let s = edge / (e1 + e2);
                e1 *= s;
                e2 *= s;
            }
        }
        (e1, e2)
    };

    let (tl_x, tr_x) = clamp_edge_shoulders(tl, tr, w);
    let (tr_y, br_y) = clamp_edge_shoulders(tr, br, h);
    let (br_x, bl_x) = clamp_edge_shoulders(br, bl, w);
    let (bl_y, tl_y) = clamp_edge_shoulders(bl, tl, h);

    let mut pb = PathBuilder::new();
    pb.move_to(tl_x, 0.0);
    pb.line_to(w - tr_x, 0.0);
    if tr > 1e-4 {
        pb.cubic_to(
            w - tr_x + tr_x * handle_ratio,
            0.0,
            w,
            tr_y - tr_y * handle_ratio,
            w,
            tr_y,
        );
    }
    pb.line_to(w, h - br_y);
    if br > 1e-4 {
        pb.cubic_to(
            w,
            h - br_y + br_y * handle_ratio,
            w - br_x + br_x * handle_ratio,
            h,
            w - br_x,
            h,
        );
    }
    pb.line_to(bl_x, h);
    if bl > 1e-4 {
        pb.cubic_to(
            bl_x - bl_x * handle_ratio,
            h,
            0.0,
            h - bl_y + bl_y * handle_ratio,
            0.0,
            h - bl_y,
        );
    }
    pb.line_to(0.0, tl_y);
    if tl > 1e-4 {
        pb.cubic_to(
            0.0,
            tl_y - tl_y * handle_ratio,
            tl_x - tl_x * handle_ratio,
            0.0,
            tl_x,
            0.0,
        );
    }
    pb.close();
    pb.finish()
}

pub(crate) fn build_ellipse_path(w: f32, h: f32, arc: Option<EllipseArc>) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = rx;
    let cy = ry;

    let Some(arc) = arc else {
        return Rect::from_xywh(0.0, 0.0, w, h).and_then(PathBuilder::from_oval);
    };
    let sweep = arc.end_angle - arc.start_angle;
    let inner_r = arc.inner_radius.clamp(0.0, 0.999);
    let is_full = sweep.abs() >= TAU - 1e-4 || sweep.abs() <= 1e-4;

    if is_full && inner_r <= 1e-4 {
        return Rect::from_xywh(0.0, 0.0, w, h).and_then(PathBuilder::from_oval);
    }

    let mut pb = PathBuilder::new();
    if is_full {
        if let Some(outer_rect) = Rect::from_xywh(0.0, 0.0, w, h) {
            pb.push_oval(outer_rect);
        }
        let irx = rx * inner_r;
        let iry = ry * inner_r;
        let inner_arc = kurbo::Arc::new(
            (f64::from(cx), f64::from(cy)),
            (f64::from(irx), f64::from(iry)),
            0.0,
            -std::f64::consts::TAU,
            0.0,
        );
        pb.move_to(cx + irx, cy);
        inner_arc.to_cubic_beziers(0.1, |p1, p2, p3| {
            pb.cubic_to(
                p1.x as f32,
                p1.y as f32,
                p2.x as f32,
                p2.y as f32,
                p3.x as f32,
                p3.y as f32,
            );
        });
        pb.close();
        return pb.finish();
    }

    let start = f64::from(arc.start_angle);
    let sweep_f64 = f64::from(sweep);
    let outer_start_x = cx + rx * arc.start_angle.cos();
    let outer_start_y = cy + ry * arc.start_angle.sin();

    let outer_arc = kurbo::Arc::new(
        (f64::from(cx), f64::from(cy)),
        (f64::from(rx), f64::from(ry)),
        start,
        sweep_f64,
        0.0,
    );

    if inner_r > 1e-4 {
        let irx = rx * inner_r;
        let iry = ry * inner_r;
        let end_angle = arc.end_angle;
        pb.move_to(outer_start_x, outer_start_y);
        outer_arc.to_cubic_beziers(0.1, |p1, p2, p3| {
            pb.cubic_to(
                p1.x as f32,
                p1.y as f32,
                p2.x as f32,
                p2.y as f32,
                p3.x as f32,
                p3.y as f32,
            );
        });
        pb.line_to(cx + irx * end_angle.cos(), cy + iry * end_angle.sin());
        let inner_arc = kurbo::Arc::new(
            (f64::from(cx), f64::from(cy)),
            (f64::from(irx), f64::from(iry)),
            f64::from(end_angle),
            -sweep_f64,
            0.0,
        );
        inner_arc.to_cubic_beziers(0.1, |p1, p2, p3| {
            pb.cubic_to(
                p1.x as f32,
                p1.y as f32,
                p2.x as f32,
                p2.y as f32,
                p3.x as f32,
                p3.y as f32,
            );
        });
        pb.close();
    } else {
        pb.move_to(cx, cy);
        pb.line_to(outer_start_x, outer_start_y);
        outer_arc.to_cubic_beziers(0.1, |p1, p2, p3| {
            pb.cubic_to(
                p1.x as f32,
                p1.y as f32,
                p2.x as f32,
                p2.y as f32,
                p3.x as f32,
                p3.y as f32,
            );
        });
        pb.close();
    }
    pb.finish()
}

pub(crate) fn build_polygon_path(w: f32, h: f32, sides: u32) -> DesignResult<Option<Path>> {
    if sides > MAX_POLYGON_SIDES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_POLYGON_SIDES",
            actual: u64::from(sides),
            max: u64::from(MAX_POLYGON_SIDES),
        });
    }
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    let sides = sides.max(3);
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = rx;
    let cy = ry;
    let mut pb = PathBuilder::new();
    for i in 0..sides {
        let angle = -FRAC_PI_2 + TAU * (i as f32 / sides as f32);
        let x = cx + rx * angle.cos();
        let y = cy + ry * angle.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    Ok(pb.finish())
}

pub(crate) fn build_star_path(
    w: f32,
    h: f32,
    points: u32,
    inner_ratio: f32,
) -> DesignResult<Option<Path>> {
    if points > MAX_POLYGON_SIDES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_POLYGON_SIDES",
            actual: u64::from(points),
            max: u64::from(MAX_POLYGON_SIDES),
        });
    }
    let points = points.max(3);
    let total = points.checked_mul(2).ok_or(DesignError::LimitExceeded {
        limit: "MAX_POLYGON_SIDES",
        actual: u64::from(points),
        max: u64::from(MAX_POLYGON_SIDES),
    })?;
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    let inner = inner_ratio.clamp(0.01, 1.0);
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = rx;
    let cy = ry;
    let mut pb = PathBuilder::new();
    for i in 0..total {
        let angle = -FRAC_PI_2 + PI * (i as f32 / points as f32);
        let r_scale = if i & 1 == 0 { 1.0 } else { inner };
        let x = cx + rx * r_scale * angle.cos();
        let y = cy + ry * r_scale * angle.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    Ok(pb.finish())
}

pub(crate) fn build_vector_path(commands: &[String]) -> Option<Path> {
    if commands.is_empty() {
        return None;
    }
    let mut pb = PathBuilder::new();
    for cmd_str in commands {
        let mut cur_x = 0.0_f64;
        let mut cur_y = 0.0_f64;
        let mut start_x = 0.0_f64;
        let mut start_y = 0.0_f64;
        let mut last_cubic_ctrl: Option<(f64, f64)> = None;
        let mut last_quad_ctrl: Option<(f64, f64)> = None;

        for seg_res in PathParser::from(cmd_str.as_str()) {
            let Ok(seg) = seg_res else {
                break;
            };
            match seg {
                SvgPathSegment::MoveTo { abs, x, y } => {
                    let nx = if abs { x } else { cur_x + x };
                    let ny = if abs { y } else { cur_y + y };
                    pb.move_to(nx as f32, ny as f32);
                    cur_x = nx;
                    cur_y = ny;
                    start_x = nx;
                    start_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::LineTo { abs, x, y } => {
                    let nx = if abs { x } else { cur_x + x };
                    let ny = if abs { y } else { cur_y + y };
                    pb.line_to(nx as f32, ny as f32);
                    cur_x = nx;
                    cur_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::HorizontalLineTo { abs, x } => {
                    let nx = if abs { x } else { cur_x + x };
                    pb.line_to(nx as f32, cur_y as f32);
                    cur_x = nx;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::VerticalLineTo { abs, y } => {
                    let ny = if abs { y } else { cur_y + y };
                    pb.line_to(cur_x as f32, ny as f32);
                    cur_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::CurveTo {
                    abs,
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    let (cx1, cy1, cx2, cy2, nx, ny) = if abs {
                        (x1, y1, x2, y2, x, y)
                    } else {
                        (
                            cur_x + x1,
                            cur_y + y1,
                            cur_x + x2,
                            cur_y + y2,
                            cur_x + x,
                            cur_y + y,
                        )
                    };
                    pb.cubic_to(
                        cx1 as f32, cy1 as f32, cx2 as f32, cy2 as f32, nx as f32, ny as f32,
                    );
                    last_cubic_ctrl = Some((cx2, cy2));
                    last_quad_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                    let (cx1, cy1) = match last_cubic_ctrl {
                        Some((px, py)) => (2.0 * cur_x - px, 2.0 * cur_y - py),
                        None => (cur_x, cur_y),
                    };
                    let (cx2, cy2, nx, ny) = if abs {
                        (x2, y2, x, y)
                    } else {
                        (cur_x + x2, cur_y + y2, cur_x + x, cur_y + y)
                    };
                    pb.cubic_to(
                        cx1 as f32, cy1 as f32, cx2 as f32, cy2 as f32, nx as f32, ny as f32,
                    );
                    last_cubic_ctrl = Some((cx2, cy2));
                    last_quad_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::Quadratic { abs, x1, y1, x, y } => {
                    let (cx1, cy1, nx, ny) = if abs {
                        (x1, y1, x, y)
                    } else {
                        (cur_x + x1, cur_y + y1, cur_x + x, cur_y + y)
                    };
                    pb.quad_to(cx1 as f32, cy1 as f32, nx as f32, ny as f32);
                    last_quad_ctrl = Some((cx1, cy1));
                    last_cubic_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::SmoothQuadratic { abs, x, y } => {
                    let (cx1, cy1) = match last_quad_ctrl {
                        Some((px, py)) => (2.0 * cur_x - px, 2.0 * cur_y - py),
                        None => (cur_x, cur_y),
                    };
                    let (nx, ny) = if abs { (x, y) } else { (cur_x + x, cur_y + y) };
                    pb.quad_to(cx1 as f32, cy1 as f32, nx as f32, ny as f32);
                    last_quad_ctrl = Some((cx1, cy1));
                    last_cubic_ctrl = None;
                    cur_x = nx;
                    cur_y = ny;
                }
                SvgPathSegment::EllipticalArc {
                    abs,
                    rx,
                    ry,
                    x_axis_rotation,
                    large_arc,
                    sweep,
                    x,
                    y,
                } => {
                    let (nx, ny) = if abs { (x, y) } else { (cur_x + x, cur_y + y) };
                    let svg_arc = kurbo::SvgArc {
                        from: kurbo::Point::new(cur_x, cur_y),
                        to: kurbo::Point::new(nx, ny),
                        radii: kurbo::Vec2::new(rx.abs(), ry.abs()),
                        x_rotation: x_axis_rotation.to_radians(),
                        large_arc,
                        sweep,
                    };
                    if let Some(arc) = kurbo::Arc::from_svg_arc(&svg_arc) {
                        arc.to_cubic_beziers(0.1, |p1, p2, p3| {
                            pb.cubic_to(
                                p1.x as f32,
                                p1.y as f32,
                                p2.x as f32,
                                p2.y as f32,
                                p3.x as f32,
                                p3.y as f32,
                            );
                        });
                    } else {
                        pb.line_to(nx as f32, ny as f32);
                    }
                    cur_x = nx;
                    cur_y = ny;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
                SvgPathSegment::ClosePath { .. } => {
                    pb.close();
                    cur_x = start_x;
                    cur_y = start_y;
                    last_cubic_ctrl = None;
                    last_quad_ctrl = None;
                }
            }
        }
    }
    pb.finish()
}

pub(crate) fn path_to_svg_d(path: &Path) -> String {
    let mut d = String::new();
    for seg in path.segments() {
        if !d.is_empty() {
            d.push(' ');
        }
        match seg {
            PathSegment::MoveTo(p) => {
                let _ = write!(
                    &mut d,
                    "M {} {}",
                    svg_export::fmt_f32(p.x),
                    svg_export::fmt_f32(p.y)
                );
            }
            PathSegment::LineTo(p) => {
                let _ = write!(
                    &mut d,
                    "L {} {}",
                    svg_export::fmt_f32(p.x),
                    svg_export::fmt_f32(p.y)
                );
            }
            PathSegment::QuadTo(p0, p1) => {
                let _ = write!(
                    &mut d,
                    "Q {} {} {} {}",
                    svg_export::fmt_f32(p0.x),
                    svg_export::fmt_f32(p0.y),
                    svg_export::fmt_f32(p1.x),
                    svg_export::fmt_f32(p1.y)
                );
            }
            PathSegment::CubicTo(p0, p1, p2) => {
                let _ = write!(
                    &mut d,
                    "C {} {} {} {} {} {}",
                    svg_export::fmt_f32(p0.x),
                    svg_export::fmt_f32(p0.y),
                    svg_export::fmt_f32(p1.x),
                    svg_export::fmt_f32(p1.y),
                    svg_export::fmt_f32(p2.x),
                    svg_export::fmt_f32(p2.y)
                );
            }
            PathSegment::Close => {
                d.push('Z');
            }
        }
    }
    d
}

fn combine_boolean_masks_in_place(acc: &mut [u8], rhs: &[u8], op: BooleanOp) {
    for (a, &b) in acc.iter_mut().zip(rhs.iter()) {
        let av = u16::from(*a);
        let bv = u16::from(b);
        *a = match op {
            BooleanOp::Union => (255 - ((255 - av) * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Subtract => ((av * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Intersect => ((av * bv + 127) / 255) as u8,
            BooleanOp::Exclude => ((av * (255 - bv) + bv * (255 - av) + 127) / 255).min(255) as u8,
        };
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_boolean_mask_into(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    world_ts: Transform,
    abs_origin: (f32, f32),
    cw: u32,
    ch: u32,
    budget: &RequestMemoryBudget,
    bool_depth: usize,
) -> DesignResult<Option<(Mask, MemoryReservation)>> {
    if bool_depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: bool_depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    if occ.children.is_empty() {
        return Ok(None);
    }
    let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);
    let (mut acc_mask, acc_res) = alloc_budgeted_mask(budget, cw, ch)?;
    let mut has_first = false;

    for (child_occ, child_src) in &occ.children {
        let Some(child_resolved) = resolve_occurrence(doc, resolved, child_occ, child_src) else {
            continue;
        };
        let child_node = child_resolved.node.as_ref();
        if !child_node.visible || child_node.opacity <= 0.0 {
            continue;
        }
        let (cx, cy, cw_node, ch_node) = resolve_occurrence_box(
            resolved,
            &child_resolved.occ_id,
            child_node,
            Some(abs_origin),
        );
        let local_ts = build_node_local_transform(
            cx - abs_origin.0,
            cy - abs_origin.1,
            cw_node,
            ch_node,
            child_node,
        );
        let child_ts = world_ts.pre_concat(local_ts);

        let rhs_opt = if child_node.kind == NodeKind::BooleanOperation {
            eval_boolean_mask_into(
                doc,
                resolved,
                &child_resolved,
                child_ts,
                (cx, cy),
                cw,
                ch,
                budget,
                bool_depth + 1,
            )?
        } else {
            let Some(child_path) = build_node_path(child_node, cw_node, ch_node)? else {
                continue;
            };
            let (mut m, r) = alloc_budgeted_mask(budget, cw, ch)?;
            m.fill_path(&child_path, resolve_fill_rule(child_node), true, child_ts);
            Some((m, r))
        };
        let Some((rhs_mask, _rhs_res)) = rhs_opt else {
            continue;
        };

        if !has_first {
            acc_mask.data_mut().copy_from_slice(rhs_mask.data());
            has_first = true;
        } else {
            combine_boolean_masks_in_place(acc_mask.data_mut(), rhs_mask.data(), op);
        }
    }

    if !has_first {
        return Ok(None);
    }
    Ok(Some((acc_mask, acc_res)))
}

pub(crate) type BooleanMaskCoverage = (u32, u32, Vec<u8>, MemoryReservation);

pub(crate) fn rasterize_boolean_mask_coverage(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    abs_origin: (f32, f32),
    bounds: (f32, f32, f32, f32),
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<BooleanMaskCoverage>> {
    let (bx, by, raw_bw, raw_bh) = bounds;
    let bw = raw_bw.max(1.0);
    let bh = raw_bh.max(1.0);
    let max_edge_f = MAX_RENDER_EDGE as f32;
    let mut scale = 1.0_f32;
    if bw.max(bh) > max_edge_f {
        scale = max_edge_f / bw.max(bh);
    }
    let mut px_w = (bw * scale).ceil().clamp(1.0, max_edge_f) as u32;
    let mut px_h = (bh * scale).ceil().clamp(1.0, max_edge_f) as u32;
    let total_px = u64::from(px_w) * u64::from(px_h);
    if total_px > MAX_RENDER_PIXELS {
        let down = ((MAX_RENDER_PIXELS as f64) / (total_px as f64)).sqrt() as f32;
        px_w = ((px_w as f32) * down).floor().clamp(1.0, max_edge_f) as u32;
        px_h = ((px_h as f32) * down).floor().clamp(1.0, max_edge_f) as u32;
    }

    let sx = (px_w as f32) / bw;
    let sy = (px_h as f32) / bh;
    let world_ts = Transform::from_scale(sx, sy).pre_translate(-bx, -by);
    let Some((mask, mask_res)) = eval_boolean_mask_into(
        doc, resolved, occ, world_ts, abs_origin, px_w, px_h, budget, 0,
    )?
    else {
        return Ok(None);
    };
    let data = mask.take();
    Ok(Some((px_w, px_h, data, mask_res)))
}
