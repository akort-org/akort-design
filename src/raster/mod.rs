pub mod paint;
pub mod pixel_diff;
pub mod svg_export;

pub use crate::limits::{MemoryReservation, RequestMemoryBudget};
pub use pixel_diff::{
    DefaultPixelComparator, DiffBounds, diff_rgba_with_bounds, diff_rgba_with_budget,
};
pub use svg_export::{export_svg, export_svg_with_assets};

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
    OccurrenceId, PageMeta, PaintKind, PreparedRenderData, ResolvedView, RgbaImage, ShapedText,
    StrokeAlign, TextData, TextDecoration, TextStyle, Transform2D,
};
use crate::layout::{
    ResolvedOccurrence, build_local_transform2d, compose_transform2d,
    compute_transformed_render_bounds, resolve_occurrence, resolve_root_occurrence,
    transformed_rect_aabb,
};
use crate::limits::{
    MAX_AST_DEPTH, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MAX_POLYGON_SIDES, MAX_RENDER_EDGE,
    MAX_RENDER_PIXELS,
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
}

#[derive(Debug)]
pub struct ArtboardRender {
    node_id: NodeId,
    output: RasterOutput,
    _reservations: Vec<MemoryReservation>,
}

impl ArtboardRender {
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    pub fn output(&self) -> &RasterOutput {
        &self.output
    }

    pub(crate) fn into_parts(self) -> (NodeId, RasterOutput, Vec<MemoryReservation>) {
        (self.node_id, self.output, self._reservations)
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
        let (output, _reservations) = self.render_node_retained(node_id, opts)?;
        Ok(output)
    }

    fn render_node_retained(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<(RasterOutput, Vec<MemoryReservation>)> {
        if let Some(page) = self.doc.pages.iter().find(|p| &p.id == node_id) {
            return self.render_page_retained(page, opts);
        }

        let target = resolve_standalone_target(self.doc, self.resolved, node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
        let (crop_x, crop_y, crop_w, crop_h) = target.crop_bounds;
        let (px_w, px_h, scale) = compute_surface_size(crop_w.max(1.0), crop_h.max(1.0), opts)?;

        let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;
        if let Some(bg) = opts.background {
            canvas.fill(paint::color_to_skia(bg, 1.0));
        }

        let mut session = RenderSession::new(self, opts.budget.clone(), scale);
        let override_world_ts = Transform::from_scale(scale, scale)
            .pre_translate(-crop_x, -crop_y)
            .pre_concat(transform2d_to_skia(target.root_world_ts));
        session.render_occurrence(
            &mut canvas,
            &target.occ.occ_id,
            &target.occ.source_id,
            Transform::identity(),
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
        let (output, _reservations) = self.render_page_retained(page, opts)?;
        Ok(output)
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
            let (output, reservations) = self.render_node_retained(child_id, opts)?;
            on_artboard(ArtboardRender {
                node_id: child_id.clone(),
                output,
                _reservations: reservations,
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
        let mut held_reservations = Vec::new();
        self.render_artboards_streaming(page_id, opts, |artboard| {
            let (node_id, output, reservations) = artboard.into_parts();
            results.push((node_id, output));
            held_reservations.extend(reservations);
            Ok(())
        })?;
        drop(held_reservations);
        Ok(results)
    }

    fn render_page_retained(
        &self,
        page: &PageMeta,
        opts: &RasterOptions,
    ) -> DesignResult<(RasterOutput, Vec<MemoryReservation>)> {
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

        let mut session = RenderSession::new(self, opts.budget.clone(), scale);
        let root_ts = Transform::from_scale(scale, scale).pre_translate(-crop_x, -crop_y);
        session.render_children_with_masks(&mut canvas, &ordered, root_ts, None, None)?;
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
) -> DesignResult<(RasterOutput, Vec<MemoryReservation>)> {
    let width = canvas.width();
    let height = canvas.height();
    let pixels = canvas.take_demultiplied();
    let image = RgbaImage {
        width,
        height,
        pixels,
        budget_guard: crate::limits::ReservationHandle::default(),
    };
    let (png_bytes, png_res) = encode_rgba_png_deterministic_budgeted(&image, budget)?;
    let png_sha256 = hex::encode(Sha256::digest(&png_bytes));
    Ok((
        RasterOutput {
            image,
            png_bytes,
            png_sha256,
            scale_applied,
            diagnostics,
        },
        vec![canvas_res, png_res],
    ))
}

struct RenderSession<'a> {
    rasterizer: &'a Rasterizer<'a>,
    budget: RequestMemoryBudget,
    scale: f32,
    retained_fonts: BTreeMap<String, (FontFaceData, MemoryReservation)>,
    decoded_images: BTreeMap<String, (Pixmap, MemoryReservation)>,
    decoded_image_lru: VecDeque<String>,
    decoded_images_total_bytes: usize,
    diagnostics: Vec<CapabilityDiagnostic>,
}

impl<'a> RenderSession<'a> {
    fn new(rasterizer: &'a Rasterizer<'a>, budget: RequestMemoryBudget, scale: f32) -> Self {
        Self {
            rasterizer,
            budget,
            scale,
            retained_fonts: BTreeMap::new(),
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
        pinned: &[&str],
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
            if pinned.contains(&oldest.as_str()) {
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

    fn try_reserve_evicting(
        &mut self,
        bytes: usize,
        pinned: &[&str],
    ) -> DesignResult<MemoryReservation> {
        if self.budget.remaining_bytes() < bytes {
            self.evict_decoded_images_until(bytes, None, pinned);
        }
        self.budget.try_reserve(bytes)
    }

    fn alloc_pixmap_evicting(
        &mut self,
        width: u32,
        height: u32,
        pinned: &[&str],
    ) -> DesignResult<(Pixmap, MemoryReservation)> {
        let bytes = usize::try_from(u64::from(width) * u64::from(height))
            .ok()
            .and_then(|p| p.checked_mul(4))
            .unwrap_or(usize::MAX);
        if self.budget.remaining_bytes() < bytes {
            self.evict_decoded_images_until(bytes, None, pinned);
        }
        alloc_budgeted_pixmap(&self.budget, width, height)
    }

    fn alloc_mask_evicting(
        &mut self,
        width: u32,
        height: u32,
        pinned: &[&str],
    ) -> DesignResult<(Mask, MemoryReservation)> {
        let bytes = usize::try_from(u64::from(width) * u64::from(height)).unwrap_or(usize::MAX);
        if self.budget.remaining_bytes() < bytes {
            self.evict_decoded_images_until(bytes, None, pinned);
        }
        alloc_budgeted_mask(&self.budget, width, height)
    }

    fn ensure_font_retained(&mut self, face_id: &str) -> DesignResult<bool> {
        if self.retained_fonts.contains_key(face_id) {
            return Ok(true);
        }
        if let Some(cs) = self.rasterizer.cosmic_shaper {
            let fetched = match cs.font_face_with_budget(face_id, &self.budget) {
                Ok(v) => v,
                Err(DesignError::LimitExceeded { .. }) if !self.decoded_images.is_empty() => {
                    self.evict_decoded_images_until(usize::MAX, None, &[]);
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
        let res = self.try_reserve_evicting(face.bytes.len(), &[])?;
        self.retained_fonts.insert(face_id.to_owned(), (face, res));
        Ok(true)
    }

    fn ensure_image_decoded(
        &mut self,
        asset_hash: &str,
        node_id: &str,
        pinned: &[&str],
    ) -> DesignResult<()> {
        if self.decoded_images.contains_key(asset_hash) {
            self.touch_decoded_image_lru(asset_hash);
            return Ok(());
        }
        let Some(bytes) = self.rasterizer.assets.get_asset(asset_hash) else {
            return Ok(());
        };
        let encoded_scratch_res = self.try_reserve_evicting(bytes.len(), pinned)?;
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
        let peak_decode_bytes =
            native_bytes
                .checked_add(decoded_bytes)
                .ok_or(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: u64::MAX,
                    max: self.budget.limit_bytes() as u64,
                })?;
        self.evict_decoded_images_until(
            peak_decode_bytes,
            Some((decoded_bytes, MAX_IMAGE_DECODED_BYTES)),
            pinned,
        );
        let mut res = self.budget.try_reserve(peak_decode_bytes)?;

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
        res.resize(decoded_bytes)?;
        drop(encoded_scratch_res);
        self.decoded_images_total_bytes =
            self.decoded_images_total_bytes.saturating_add(res.bytes());
        self.decoded_images
            .insert(asset_hash.to_owned(), (pixmap, res));
        self.touch_decoded_image_lru(asset_hash);
        Ok(())
    }

    fn preload_node_images(&mut self, node: &NodeRecord) -> DesignResult<Vec<String>> {
        let mut hashes: Vec<String> = Vec::new();
        let mut push_unique = |hash: &str| {
            if !hashes.iter().any(|h| h == hash) {
                hashes.push(hash.to_owned());
            }
        };
        for fill in &node.fills {
            if !fill.visible {
                continue;
            }
            match &fill.kind {
                PaintKind::Image { asset_hash, .. } => push_unique(asset_hash),
                PaintKind::Video {
                    poster_hash: Some(hash),
                    ..
                } => push_unique(hash),
                _ => {}
            }
        }
        for stroke in &node.strokes {
            if !stroke.paint.visible {
                continue;
            }
            match &stroke.paint.kind {
                PaintKind::Image { asset_hash, .. } => push_unique(asset_hash),
                PaintKind::Video {
                    poster_hash: Some(hash),
                    ..
                } => push_unique(hash),
                _ => {}
            }
        }
        if let Some(asset_hash) = &node.image_asset {
            push_unique(asset_hash);
        }
        let pinned: Vec<&str> = hashes.iter().map(String::as_str).collect();
        for hash in &hashes {
            self.ensure_image_decoded(hash, node.id.as_str(), &pinned)?;
        }
        Ok(hashes)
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
        let world_ts = if let Some(forced) = override_world_ts {
            forced
        } else {
            let (local_x, local_y) = match parent_origin {
                Some((px, py)) => (abs_x - px, abs_y - py),
                None => (abs_x, abs_y),
            };
            let node_local_ts = build_node_local_transform(local_x, local_y, w, h, node);
            parent_ts.pre_concat(node_local_ts)
        };

        let layer_blur_radius =
            node.effects
                .iter()
                .filter(|e| e.visible)
                .find_map(|e| match e.kind {
                    EffectKind::LayerBlur { radius } if radius > 0.0 => Some(radius),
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
            let (mut blended, blended_res) = self.alloc_pixmap_evicting(cw, ch, &[])?;
            blended.data_mut().copy_from_slice(target.data());
            self.apply_background_blurs(&mut blended, node, w, h, world_ts, clip_mask)?;
            self.render_node_content_without_bg_blur(
                &mut blended,
                &resolved_occ.occ_id,
                &resolved_occ.source_id,
                node,
                &resolved_occ.children,
                world_ts,
                (abs_x, abs_y),
                w,
                h,
                clip_mask,
            )?;

            let alpha = node.opacity.clamp(0.0, 1.0);
            let clip_data = clip_mask.and_then(|m| {
                if m.width() == cw && m.height() == ch {
                    Some(m.data())
                } else {
                    None
                }
            });

            if let Some(radius) = layer_blur_radius {
                let pixels = (cw as usize).saturating_mul(ch as usize);
                let delta_bytes = pixels.checked_mul(std::mem::size_of::<[f32; 4]>()).ok_or(
                    DesignError::LimitExceeded {
                        limit: "MAX_PEAK_REQUEST_BYTES",
                        actual: u64::MAX,
                        max: self.budget.limit_bytes() as u64,
                    },
                )?;
                let _delta_res = self.try_reserve_evicting(delta_bytes, &[])?;
                let mut delta: Vec<[f32; 4]> = Vec::with_capacity(pixels);
                for (bp, tp) in blended.pixels().iter().zip(target.pixels().iter()) {
                    delta.push([
                        f32::from(bp.red()) - f32::from(tp.red()),
                        f32::from(bp.green()) - f32::from(tp.green()),
                        f32::from(bp.blue()) - f32::from(tp.blue()),
                        f32::from(bp.alpha()) - f32::from(tp.alpha()),
                    ]);
                }
                drop(blended);
                drop(blended_res);

                let sigma = radius * self.scale * 0.5;
                if self.budget.remaining_bytes() < delta_bytes {
                    self.evict_decoded_images_until(delta_bytes, None, &[]);
                }
                gaussian_blur_rgba_f32(&mut delta, cw, ch, sigma, &self.budget)?;

                for (idx, (dst, d)) in target.pixels_mut().iter_mut().zip(delta.iter()).enumerate()
                {
                    let eff_alpha = match clip_data {
                        Some(cd) => {
                            let cov = cd[idx];
                            if cov == 0 {
                                continue;
                            }
                            alpha * (f32::from(cov) / 255.0)
                        }
                        None => alpha,
                    };
                    let na = (f32::from(dst.alpha()) + eff_alpha * d[3])
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    let max_c = f32::from(na);
                    let nr = (f32::from(dst.red()) + eff_alpha * d[0])
                        .round()
                        .clamp(0.0, max_c) as u8;
                    let ng = (f32::from(dst.green()) + eff_alpha * d[1])
                        .round()
                        .clamp(0.0, max_c) as u8;
                    let nb = (f32::from(dst.blue()) + eff_alpha * d[2])
                        .round()
                        .clamp(0.0, max_c) as u8;
                    *dst = PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                        .unwrap_or(PremultipliedColorU8::TRANSPARENT);
                }
                return Ok(());
            }

            for (idx, (dst, src)) in target
                .pixels_mut()
                .iter_mut()
                .zip(blended.pixels().iter())
                .enumerate()
            {
                let eff_alpha = match clip_data {
                    Some(cd) => {
                        let cov = cd[idx];
                        if cov == 0 {
                            continue;
                        }
                        alpha * (f32::from(cov) / 255.0)
                    }
                    None => alpha,
                };
                if eff_alpha <= 0.0 || *dst == *src {
                    continue;
                }
                *dst = lerp_premul_pixel(*dst, *src, eff_alpha);
            }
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

        // BackgroundBlur must sample the parent target backdrop before isolated compositing.
        self.apply_background_blurs(target, node, w, h, world_ts, clip_mask)?;

        let (mut layer, _layer_res) =
            self.alloc_pixmap_evicting(target.width(), target.height(), &[])?;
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
            let sigma = radius * self.scale * 0.5;
            let blur_scratch = (layer.width() as usize)
                .saturating_mul(layer.height() as usize)
                .saturating_mul(4);
            if self.budget.remaining_bytes() < blur_scratch {
                self.evict_decoded_images_until(blur_scratch, None, &[]);
            }
            paint::gaussian_blur_pixmap(&mut layer, sigma, &self.budget)?;
        }

        let opacity = node.opacity.clamp(0.0, 1.0);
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
        self.apply_background_blurs(target, node, w, h, world_ts, clip_mask)?;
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
        let pinned_hashes = self.preload_node_images(node)?;
        let pinned_refs: Vec<&str> = pinned_hashes.iter().map(String::as_str).collect();

        if node.kind == NodeKind::BooleanOperation {
            return self.render_boolean_operation(
                target,
                node,
                children,
                world_ts,
                abs_origin,
                w,
                h,
                clip_mask,
                &pinned_refs,
            );
        }

        let shape_path = build_node_path(node, w, h)?;
        let fill_rule = resolve_fill_rule(node);

        if let Some(path) = &shape_path {
            self.apply_drop_shadows(
                target,
                node,
                path,
                fill_rule,
                world_ts,
                clip_mask,
                &pinned_refs,
            )?;
        }

        match node.kind {
            NodeKind::Text => {
                if !self.render_prepared_text_glyphs(
                    target, occ_id, source_id, node, w, h, world_ts, clip_mask,
                )? && let Some(text) = &node.text
                {
                    self.render_text(target, node, text, w, h, world_ts, clip_mask)?;
                }
            }
            NodeKind::TextPath => {
                if !self.render_preserved_text_path_glyphs(target, node, world_ts, clip_mask)?
                    && !self.render_prepared_text_glyphs(
                        target, occ_id, source_id, node, w, h, world_ts, clip_mask,
                    )?
                {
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
                self.render_icon(target, node, w, h, world_ts, clip_mask)?;
            }
            _ => {
                if let Some(path) = &shape_path {
                    for fill in &node.fills {
                        let img_ref = match &fill.kind {
                            PaintKind::Image { asset_hash, .. } => {
                                self.decoded_images.get(asset_hash).map(|(p, _)| p)
                            }
                            PaintKind::Video {
                                poster_hash: Some(hash),
                                ..
                            } => self.decoded_images.get(hash).map(|(p, _)| p),
                            _ => None,
                        };
                        let mut fill_target = paint::FillTarget {
                            pixmap: target,
                            path,
                            fill_rule,
                            transform: world_ts,
                            node_w: w,
                            node_h: h,
                            clip_mask,
                            budget: &self.budget,
                        };
                        paint::paint_fill(
                            &mut fill_target,
                            fill,
                            node.id.as_str(),
                            img_ref,
                            &mut self.diagnostics,
                        )?;
                    }
                    if node.kind == NodeKind::Image
                        && node.fills.is_empty()
                        && let Some(asset_hash) = &node.image_asset
                        && let Some((img, _)) = self.decoded_images.get(asset_hash)
                    {
                        let synthetic = crate::ir::Paint {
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
                        let mut fill_target = paint::FillTarget {
                            pixmap: target,
                            path,
                            fill_rule,
                            transform: world_ts,
                            node_w: w,
                            node_h: h,
                            clip_mask,
                            budget: &self.budget,
                        };
                        paint::paint_fill(
                            &mut fill_target,
                            &synthetic,
                            node.id.as_str(),
                            Some(img),
                            &mut self.diagnostics,
                        )?;
                    }
                    self.apply_inner_shadows(
                        target,
                        node,
                        path,
                        fill_rule,
                        world_ts,
                        clip_mask,
                        &pinned_refs,
                    )?;
                    let mut stroke_target = paint::FillTarget {
                        pixmap: target,
                        path,
                        fill_rule,
                        transform: world_ts,
                        node_w: w,
                        node_h: h,
                        clip_mask,
                        budget: &self.budget,
                    };
                    paint::paint_strokes(
                        &mut stroke_target,
                        node,
                        &self.decoded_images,
                        &mut self.diagnostics,
                    )?;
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
            let (mut mask, res) =
                self.alloc_mask_evicting(target.width(), target.height(), &pinned_refs)?;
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
                    self.alloc_pixmap_evicting(target.width(), target.height(), &[])?;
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
                    let next_override = if parent_origin.is_none() {
                        self.rasterizer
                            .resolved
                            .world_transforms
                            .get(next_occ)
                            .copied()
                            .map(|wt| parent_ts.pre_concat(transform2d_to_skia(wt)))
                    } else {
                        None
                    };
                    self.render_occurrence(
                        &mut masked_group,
                        next_occ,
                        next_src,
                        parent_ts,
                        parent_origin,
                        next_override,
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
            let child_override = if parent_origin.is_none() {
                self.rasterizer
                    .resolved
                    .world_transforms
                    .get(&child_resolved.occ_id)
                    .copied()
                    .map(|wt| parent_ts.pre_concat(transform2d_to_skia(wt)))
            } else {
                None
            };
            self.render_occurrence(
                target,
                child_occ,
                child_src,
                parent_ts,
                parent_origin,
                child_override,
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
        let mask_override = if parent_origin.is_none() {
            self.rasterizer
                .resolved
                .world_transforms
                .get(mask_occ)
                .copied()
                .map(|wt| parent_ts.pre_concat(transform2d_to_skia(wt)))
        } else {
            None
        };
        let mask_kind = mask_node.mask_kind.unwrap_or(MaskKind::Alpha);
        if mask_kind == MaskKind::Vector {
            let (mut mask, res) = self.alloc_mask_evicting(width, height, &[])?;
            let (abs_x, abs_y, w, h) = resolve_occurrence_box(
                self.rasterizer.resolved,
                mask_occ,
                mask_node,
                parent_origin,
            );
            let world_ts = if let Some(forced) = mask_override {
                forced
            } else {
                let (lx, ly) = match parent_origin {
                    Some((px, py)) => (abs_x - px, abs_y - py),
                    None => (abs_x, abs_y),
                };
                let local_ts = build_node_local_transform(lx, ly, w, h, mask_node);
                parent_ts.pre_concat(local_ts)
            };
            if let Some(path) = build_node_path(mask_node, w, h)? {
                mask.fill_path(&path, resolve_fill_rule(mask_node), true, world_ts);
            }
            return Ok((mask, res));
        }

        let (mut mask_pix, _pix_res) = self.alloc_pixmap_evicting(width, height, &[])?;
        self.render_occurrence(
            &mut mask_pix,
            mask_occ,
            mask_src,
            parent_ts,
            parent_origin,
            mask_override,
            None,
        )?;
        let mask_type = match mask_kind {
            MaskKind::Luminance => MaskType::Luminance,
            MaskKind::Alpha | MaskKind::Vector => MaskType::Alpha,
        };
        let mask_bytes = (width as usize).saturating_mul(height as usize);
        let mask_res = self.try_reserve_evicting(mask_bytes, &[])?;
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
        pinned: &[&str],
    ) -> DesignResult<Option<(Mask, MemoryReservation)>> {
        if children.is_empty() {
            return Ok(None);
        }
        let op = node.boolean_op.unwrap_or(BooleanOp::Union);
        let (mut acc_mask, acc_res) = self.alloc_mask_evicting(cw, ch, pinned)?;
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
            let local_ts = build_node_local_transform(
                cx - abs_origin.0,
                cy - abs_origin.1,
                cw_node,
                ch_node,
                child_node,
            );
            let child_ts = world_ts.pre_concat(local_ts);

            let rhs_opt = if child_node.kind == NodeKind::BooleanOperation {
                self.build_boolean_mask(
                    child_node,
                    &child_resolved.children,
                    child_ts,
                    (cx, cy),
                    cw,
                    ch,
                    pinned,
                )?
            } else {
                let Some(child_path) = build_node_path(child_node, cw_node, ch_node)? else {
                    continue;
                };
                let rule = resolve_fill_rule(child_node);
                let (mut m, r) = self.alloc_mask_evicting(cw, ch, pinned)?;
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
        pinned: &[&str],
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let Some((raw_mask, _raw_res)) =
            self.build_boolean_mask(node, children, world_ts, abs_origin, cw, ch, pinned)?
        else {
            if let Some(path) = node
                .vector
                .as_ref()
                .and_then(|v| build_vector_path(&v.path_commands))
            {
                let fill_rule = resolve_fill_rule(node);
                self.apply_drop_shadows(
                    target, node, &path, fill_rule, world_ts, clip_mask, pinned,
                )?;
                for fill in &node.fills {
                    let img_ref = lookup_paint_image(&self.decoded_images, fill);
                    let mut fill_target = paint::FillTarget {
                        pixmap: target,
                        path: &path,
                        fill_rule,
                        transform: world_ts,
                        node_w: w,
                        node_h: h,
                        clip_mask,
                        budget: &self.budget,
                    };
                    paint::paint_fill(
                        &mut fill_target,
                        fill,
                        node.id.as_str(),
                        img_ref,
                        &mut self.diagnostics,
                    )?;
                }
                self.apply_inner_shadows(
                    target, node, &path, fill_rule, world_ts, clip_mask, pinned,
                )?;
                let mut stroke_target = paint::FillTarget {
                    pixmap: target,
                    path: &path,
                    fill_rule,
                    transform: world_ts,
                    node_w: w,
                    node_h: h,
                    clip_mask,
                    budget: &self.budget,
                };
                paint::paint_strokes(
                    &mut stroke_target,
                    node,
                    &self.decoded_images,
                    &mut self.diagnostics,
                )?;
            }
            return Ok(());
        };

        let Some(raw_bounds) = mask_nonzero_bounds(&raw_mask) else {
            return Ok(());
        };

        self.apply_drop_shadows_from_mask(target, node, &raw_mask, raw_bounds, clip_mask, pinned)?;

        let max_stroke_weight = node
            .strokes
            .iter()
            .filter(|s| s.paint.visible && s.paint.opacity > 0.0 && s.weight > 0.0)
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
            return Ok(());
        };

        if !node.fills.is_empty() {
            let clipped_fill = if let Some(parent_clip) = clip_mask {
                let (mut m, r) = self.alloc_mask_evicting(cw, ch, pinned)?;
                m.data_mut().copy_from_slice(raw_mask.data());
                intersect_mask_in_place(&mut m, parent_clip);
                Some((m, r))
            } else {
                None
            };
            let fill_clip = clipped_fill.as_ref().map_or(&raw_mask, |(m, _)| m);
            for fill in &node.fills {
                let img_ref = lookup_paint_image(&self.decoded_images, fill);
                let mut fill_target = paint::FillTarget {
                    pixmap: target,
                    path: &paint_rect_path,
                    fill_rule: FillRule::Winding,
                    transform: world_ts,
                    node_w: w,
                    node_h: h,
                    clip_mask: Some(fill_clip),
                    budget: &self.budget,
                };
                paint::paint_fill(
                    &mut fill_target,
                    fill,
                    node.id.as_str(),
                    img_ref,
                    &mut self.diagnostics,
                )?;
            }
        }

        self.apply_inner_shadows_from_mask(target, node, &raw_mask, raw_bounds, clip_mask, pinned)?;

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
            pinned,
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
        pinned: &[&str],
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i32 = cw as i32;
        let ch_i32 = ch as i32;
        let cw_usize = cw as usize;
        let (bx0, by0, bx1, by1) = raw_bounds;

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
            let sigma = (radius * self.scale * 0.5).max(0.0);
            let spread_px = (spread * self.scale).round() as i32;
            let ox = (offset_x * self.scale).round() as i32;
            let oy = (offset_y * self.scale).round() as i32;
            let pad = (sigma * 3.0).ceil() as i32 + spread_px.abs() + 2;

            let min_x = (bx0.min(bx0.saturating_add(ox)) - pad).max(0);
            let min_y = (by0.min(by0.saturating_add(oy)) - pad).max(0);
            let max_x = (bx1.max(bx1.saturating_add(ox)) + pad).min(cw_i32);
            let max_y = (by1.max(by1.saturating_add(oy)) + pad).min(ch_i32);
            if min_x >= max_x || min_y >= max_y {
                continue;
            }
            let rw = (max_x - min_x) as u32;
            let rh = (max_y - min_y) as u32;
            let rw_usize = rw as usize;

            let (mut shadow_mask, _sm_res) = self.alloc_mask_evicting(rw, rh, pinned)?;
            {
                let raw_data = raw_mask.data();
                let dst_data = shadow_mask.data_mut();
                for dy in 0..rh as i32 {
                    let sy = i64::from(min_y) + i64::from(dy) - i64::from(oy);
                    if sy < 0 || sy >= i64::from(ch_i32) {
                        continue;
                    }
                    let src_row = (sy as usize) * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    for dx in 0..rw as i32 {
                        let sx = i64::from(min_x) + i64::from(dx) - i64::from(ox);
                        if sx >= 0 && sx < i64::from(cw_i32) {
                            dst_data[dst_row + dx as usize] = raw_data[src_row + sx as usize];
                        }
                    }
                }
            }

            let alpha_scratch = rw_usize.saturating_mul(rh as usize);
            if spread_px != 0 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::dilate_or_erode_alpha(
                    shadow_mask.data_mut(),
                    rw,
                    rh,
                    spread_px,
                    &self.budget,
                )?;
            }
            if sigma > 0.05 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::gaussian_blur_alpha(shadow_mask.data_mut(), rw, rh, sigma, &self.budget)?;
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

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh, pinned)?;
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
        pinned: &[&str],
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
        let cw_i32 = cw as i32;
        let ch_i32 = ch as i32;
        let cw_usize = cw as usize;
        let (bx0, by0, bx1, by1) = raw_bounds;

        // Keep a 1px virtual zero border so standalone shapes touching canvas edges still blur inward.
        let (mut min_x, mut max_x) = if ((bx1 - bx0) + 2) as u32 > MAX_RENDER_EDGE {
            (bx0.max(0), bx1.min(cw_i32))
        } else {
            (bx0 - 1, bx1 + 1)
        };
        let (mut min_y, mut max_y) = if ((by1 - by0) + 2) as u32 > MAX_RENDER_EDGE {
            (by0.max(0), by1.min(ch_i32))
        } else {
            (by0 - 1, by1 + 1)
        };
        if u64::from((max_x - min_x) as u32) * u64::from((max_y - min_y) as u32) > MAX_RENDER_PIXELS
        {
            min_x = bx0.max(0);
            max_x = bx1.min(cw_i32);
            min_y = by0.max(0);
            max_y = by1.min(ch_i32);
        }
        if min_x >= max_x || min_y >= max_y {
            return Ok(());
        }
        let rw = (max_x - min_x) as u32;
        let rh = (max_y - min_y) as u32;
        let rw_usize = rw as usize;

        let (mut shape_mask, _sm_res) = self.alloc_mask_evicting(rw, rh, pinned)?;
        {
            let raw_data = raw_mask.data();
            let dst_data = shape_mask.data_mut();
            let y_start = (-min_y).max(0);
            let y_end = (ch_i32 - min_y).min(rh as i32);
            let x_start = (-min_x).max(0);
            let x_end = (cw_i32 - min_x).min(rw as i32);
            if x_start < x_end {
                for dy in y_start..y_end {
                    let sy = (min_y + dy) as usize;
                    let src_row = sy * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    let sx0 = (min_x + x_start) as usize;
                    let sx1 = (min_x + x_end) as usize;
                    let dx0 = x_start as usize;
                    let dx1 = x_end as usize;
                    dst_data[dst_row + dx0..dst_row + dx1]
                        .copy_from_slice(&raw_data[src_row + sx0..src_row + sx1]);
                }
            }
        }

        let alpha_scratch = rw_usize.saturating_mul(rh as usize);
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
            let sigma = (radius * self.scale * 0.5).max(0.0);
            let spread_px = (spread * self.scale).round() as i32;
            let ox = (offset_x * self.scale).round() as i32;
            let oy = (offset_y * self.scale).round() as i32;

            let (mut inv_mask, _im_res) = self.alloc_mask_evicting(rw, rh, pinned)?;
            {
                let raw_data = raw_mask.data();
                let dst_data = inv_mask.data_mut();
                for dy in 0..rh as i32 {
                    let sy = i64::from(min_y) + i64::from(dy) - i64::from(oy);
                    if sy < 0 || sy >= i64::from(ch_i32) {
                        continue;
                    }
                    let src_row = (sy as usize) * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    for dx in 0..rw as i32 {
                        let sx = i64::from(min_x) + i64::from(dx) - i64::from(ox);
                        if sx >= 0 && sx < i64::from(cw_i32) {
                            dst_data[dst_row + dx as usize] = raw_data[src_row + sx as usize];
                        }
                    }
                }
            }
            inv_mask.invert();

            if spread_px != 0 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::dilate_or_erode_alpha(inv_mask.data_mut(), rw, rh, spread_px, &self.budget)?;
            }
            if sigma > 0.05 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::gaussian_blur_alpha(inv_mask.data_mut(), rw, rh, sigma, &self.budget)?;
            }
            intersect_mask_in_place(&mut inv_mask, &shape_mask);

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh, pinned)?;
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
        pinned: &[&str],
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i32 = cw as i32;
        let ch_i32 = ch as i32;
        let cw_usize = cw as usize;
        let (bx0, by0, bx1, by1) = raw_bounds;

        for stroke in &node.strokes {
            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 || stroke.weight <= 0.0 {
                continue;
            }
            let w_px = (stroke.weight * self.scale).min(256.0);
            let (out_r, in_r) = match stroke.align {
                StrokeAlign::Inside => (0_i32, w_px.round().max(1.0) as i32),
                StrokeAlign::Outside => (w_px.round().max(1.0) as i32, 0_i32),
                StrokeAlign::Center => (
                    (w_px * 0.5).ceil().max(1.0) as i32,
                    (w_px * 0.5).floor().max(0.0) as i32,
                ),
            };
            let pad = out_r.max(in_r).min(128) + 1;
            let (mut buf_min_x, mut buf_max_x) = if ((bx1 - bx0) + 2 * pad) as u32 > MAX_RENDER_EDGE
            {
                ((bx0 - pad).max(0), (bx1 + pad).min(cw_i32))
            } else {
                (bx0 - pad, bx1 + pad)
            };
            let (mut buf_min_y, mut buf_max_y) = if ((by1 - by0) + 2 * pad) as u32 > MAX_RENDER_EDGE
            {
                ((by0 - pad).max(0), (by1 + pad).min(ch_i32))
            } else {
                (by0 - pad, by1 + pad)
            };
            if u64::from((buf_max_x - buf_min_x) as u32) * u64::from((buf_max_y - buf_min_y) as u32)
                > MAX_RENDER_PIXELS
            {
                buf_min_x = (bx0 - pad).max(0);
                buf_max_x = (bx1 + pad).min(cw_i32);
                buf_min_y = (by0 - pad).max(0);
                buf_max_y = (by1 + pad).min(ch_i32);
            }
            if buf_min_x >= buf_max_x || buf_min_y >= buf_max_y {
                continue;
            }
            let bw = (buf_max_x - buf_min_x) as u32;
            let bh = (buf_max_y - buf_min_y) as u32;
            let bw_usize = bw as usize;
            let buf_bytes = bw_usize.saturating_mul(bh as usize);

            let base_res = self.try_reserve_evicting(buf_bytes, pinned)?;
            let mut base_buf = vec![0_u8; buf_bytes];
            {
                let raw_data = raw_mask.data();
                let y_start = (-buf_min_y).max(0);
                let y_end = (ch_i32 - buf_min_y).min(bh as i32);
                let x_start = (-buf_min_x).max(0);
                let x_end = (cw_i32 - buf_min_x).min(bw as i32);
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

            let other_res = self.try_reserve_evicting(buf_bytes, pinned)?;
            let mut outer_buf = base_buf.clone();
            let mut inner_buf = base_buf;
            if out_r > 0 {
                if self.budget.remaining_bytes() < buf_bytes {
                    self.evict_decoded_images_until(buf_bytes, None, pinned);
                }
                paint::dilate_or_erode_alpha(&mut outer_buf, bw, bh, out_r, &self.budget)?;
            }
            if in_r > 0 {
                if self.budget.remaining_bytes() < buf_bytes {
                    self.evict_decoded_images_until(buf_bytes, None, pinned);
                }
                paint::dilate_or_erode_alpha(&mut inner_buf, bw, bh, -in_r, &self.budget)?;
            }

            let (mut stroke_mask, _sm_res) = self.alloc_mask_evicting(cw, ch, pinned)?;
            {
                let dst_data = stroke_mask.data_mut();
                let y_start = (-buf_min_y).max(0);
                let y_end = (ch_i32 - buf_min_y).min(bh as i32);
                let x_start = (-buf_min_x).max(0);
                let x_end = (cw_i32 - buf_min_x).min(bw as i32);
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

            let img_ref = lookup_paint_image(&self.decoded_images, &stroke.paint);
            let mut fill_target = paint::FillTarget {
                pixmap: target,
                path: paint_rect_path,
                fill_rule: FillRule::Winding,
                transform: world_ts,
                node_w: w,
                node_h: h,
                clip_mask: Some(&stroke_mask),
                budget: &self.budget,
            };
            paint::paint_fill(
                &mut fill_target,
                &stroke.paint,
                node.id.as_str(),
                img_ref,
                &mut self.diagnostics,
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
        pinned: &[&str],
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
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
            let sigma = (radius * self.scale * 0.5).max(0.0);
            let spread_px = (spread * self.scale).round() as i32;
            let ox = offset_x * self.scale;
            let oy = offset_y * self.scale;
            let pad = (sigma * 3.0).ceil() as i32 + spread_px.abs() + 2;

            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let min_x = (b.left().min(b.left() + ox).floor() as i32 - pad).max(0);
            let min_y = (b.top().min(b.top() + oy).floor() as i32 - pad).max(0);
            let max_x = (b.right().max(b.right() + ox).ceil() as i32 + pad).min(cw as i32);
            let max_y = (b.bottom().max(b.bottom() + oy).ceil() as i32 + pad).min(ch as i32);
            if min_x >= max_x || min_y >= max_y {
                continue;
            }
            let rw = (max_x - min_x) as u32;
            let rh = (max_y - min_y) as u32;

            let (mut shadow_mask, _sm_res) = self.alloc_mask_evicting(rw, rh, pinned)?;
            let shifted_ts = world_ts.post_translate(ox - min_x as f32, oy - min_y as f32);
            shadow_mask.fill_path(path, fill_rule, true, shifted_ts);

            let alpha_scratch = (rw as usize).saturating_mul(rh as usize);
            if spread_px != 0 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::dilate_or_erode_alpha(
                    shadow_mask.data_mut(),
                    rw,
                    rh,
                    spread_px,
                    &self.budget,
                )?;
            }
            if sigma > 0.05 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::gaussian_blur_alpha(shadow_mask.data_mut(), rw, rh, sigma, &self.budget)?;
            }

            if !show_shadow_behind_node {
                let (mut node_mask, _nm_res) = self.alloc_mask_evicting(rw, rh, pinned)?;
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

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh, pinned)?;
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
        pinned: &[&str],
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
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
            let sigma = (radius * self.scale * 0.5).max(0.0);
            let spread_px = (spread * self.scale).round() as i32;
            let ox = offset_x * self.scale;
            let oy = offset_y * self.scale;

            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let min_x = (b.left().floor() as i32 - 1).max(0);
            let min_y = (b.top().floor() as i32 - 1).max(0);
            let max_x = (b.right().ceil() as i32 + 1).min(cw as i32);
            let max_y = (b.bottom().ceil() as i32 + 1).min(ch as i32);
            if min_x >= max_x || min_y >= max_y {
                continue;
            }
            let rw = (max_x - min_x) as u32;
            let rh = (max_y - min_y) as u32;

            let (mut shape_mask, _sm_res) = self.alloc_mask_evicting(rw, rh, pinned)?;
            let base_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
            shape_mask.fill_path(path, fill_rule, true, base_ts);

            let (mut inv_mask, _im_res) = self.alloc_mask_evicting(rw, rh, pinned)?;
            let shifted_ts = world_ts.post_translate(ox - min_x as f32, oy - min_y as f32);
            inv_mask.fill_path(path, fill_rule, true, shifted_ts);
            inv_mask.invert();

            let alpha_scratch = (rw as usize).saturating_mul(rh as usize);
            if spread_px != 0 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::dilate_or_erode_alpha(inv_mask.data_mut(), rw, rh, spread_px, &self.budget)?;
            }
            if sigma > 0.05 {
                if self.budget.remaining_bytes() < alpha_scratch {
                    self.evict_decoded_images_until(alpha_scratch, None, pinned);
                }
                paint::gaussian_blur_alpha(inv_mask.data_mut(), rw, rh, sigma, &self.budget)?;
            }
            intersect_mask_in_place(&mut inv_mask, &shape_mask);

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh, pinned)?;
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

    fn apply_background_blurs(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let Some(path) = build_node_path(node, w, h)? else {
            return Ok(());
        };
        let fill_rule = resolve_fill_rule(node);
        let cw = target.width();
        let ch = target.height();

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::BackgroundBlur { radius } = effect.kind else {
                continue;
            };
            let sigma = (radius * self.scale * 0.5).max(0.0);
            if sigma <= 0.05 {
                continue;
            }
            let pad = (sigma * 3.0).ceil() as i32 + 1;
            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let min_x = (b.left().floor() as i32 - pad).max(0);
            let min_y = (b.top().floor() as i32 - pad).max(0);
            let max_x = (b.right().ceil() as i32 + pad).min(cw as i32);
            let max_y = (b.bottom().ceil() as i32 + pad).min(ch as i32);
            if min_x >= max_x || min_y >= max_y {
                continue;
            }
            let rw = (max_x - min_x) as u32;
            let rh = (max_y - min_y) as u32;

            let Some(rect) = IntRect::from_xywh(min_x, min_y, rw, rh) else {
                continue;
            };
            let backdrop_bytes = (rw as usize)
                .checked_mul(rh as usize)
                .and_then(|p| p.checked_mul(4))
                .unwrap_or(usize::MAX);
            let _backdrop_res = self.try_reserve_evicting(backdrop_bytes, &[])?;
            let Some(mut backdrop) = target.clone_rect(rect) else {
                continue;
            };

            if self.budget.remaining_bytes() < backdrop_bytes {
                self.evict_decoded_images_until(backdrop_bytes, None, &[]);
            }
            paint::gaussian_blur_pixmap(&mut backdrop, sigma, &self.budget)?;

            let (mut shape_mask, _mask_res) = self.alloc_mask_evicting(rw, rh, &[])?;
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
                    let t = f32::from(cov) / 255.0;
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
                    self.evict_decoded_images_until(usize::MAX, None, &[]);
                    cs.shape_text_with_budget(text, max_w, max_h, &self.budget)?
                }
                Err(err) => return Err(err),
            }
        } else {
            self.rasterizer.shaper.shape_text(text, max_w, max_h)?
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

        for run in &shaped.runs {
            if run.glyphs.is_empty() || run.font_size <= 0.0 {
                continue;
            }
            let face_data: &FontFaceData = if let Some(prepared_face) = self
                .rasterizer
                .prepared
                .and_then(|p| p.font_faces.get(&run.face_id))
            {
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
            let location = font_ref
                .axes()
                .location([(Tag::new(b"wght"), f32::from(run.font_weight))]);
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
        if prepared.invalidated_nodes.contains(&node.id)
            || prepared.invalidated_nodes.contains(source_id)
        {
            return Ok(false);
        }
        let direct_occ = OccurrenceId::new(node.id.as_str());
        let source_occ = node.source_id.as_ref().map(OccurrenceId::from_source);
        if has_text_altering_binding(
            self.rasterizer.resolved,
            occ_id,
            source_id,
            node,
            &direct_occ,
            source_occ.as_ref(),
        ) {
            return Ok(false);
        }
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

        let (mut scratch, _res) =
            self.alloc_pixmap_evicting(target.width(), target.height(), &[])?;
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

fn lookup_paint_image<'a>(
    decoded_images: &'a BTreeMap<String, (Pixmap, MemoryReservation)>,
    paint: &crate::ir::Paint,
) -> Option<&'a Pixmap> {
    match &paint.kind {
        PaintKind::Image { asset_hash, .. } => decoded_images.get(asset_hash).map(|(p, _)| p),
        PaintKind::Video {
            poster_hash: Some(hash),
            ..
        } => decoded_images.get(hash).map(|(p, _)| p),
        _ => None,
    }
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
        let pad_px = (max_stroke_weight * scale).ceil().min(256.0) + 2.0;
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

pub(crate) fn resolve_fill_rule(node: &NodeRecord) -> FillRule {
    if let Some(rule) = node.vector.as_ref().and_then(|v| v.winding_rule.as_deref())
        && rule.eq_ignore_ascii_case("evenodd")
    {
        return FillRule::EvenOdd;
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

pub(crate) fn resolve_standalone_target<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    node_id: &NodeId,
) -> Option<StandaloneTarget<'a>> {
    let path = collect_node_ancestor_path(doc, node_id);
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
        let next = resolve_occurrence(doc, resolved, &next_occ_id, &next_src_id)?;
        let p_origin = (cur_abs_x, cur_abs_y);
        let (nx, ny, nw, nh) =
            resolve_occurrence_box(resolved, &next.occ_id, &next.node, Some(p_origin));
        let local_x = nx - p_origin.0;
        let local_y = ny - p_origin.1;
        cur_world_ts = resolved
            .world_transforms
            .get(&next.occ_id)
            .copied()
            .unwrap_or_else(|| {
                compose_transform2d(
                    cur_world_ts,
                    build_local_transform2d(local_x, local_y, nw, nh, &next.node),
                )
            });
        parent_origin = Some(p_origin);
        cur_abs_x = nx;
        cur_abs_y = ny;
        cur_w = nw;
        cur_h = nh;
        cur = next;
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
    let (local_x, local_y) = match parent_origin {
        Some((px, py)) => (abs_x - px, abs_y - py),
        None => (abs_x, abs_y),
    };
    let world_ts = if let Some(wt) = resolved.world_transforms.get(&occ.occ_id) {
        *wt
    } else {
        let local_ts = build_local_transform2d(local_x, local_y, w, h, node);
        match parent_world_ts {
            Some(p_ts) => compose_transform2d(p_ts, local_ts),
            None => local_ts,
        }
    };

    if let Some(lb) = lookup_layout_box(resolved, &occ.occ_id, node)
        && lb.render_x.is_finite()
        && lb.render_y.is_finite()
        && lb.render_width.is_finite()
        && lb.render_height.is_finite()
        && lb.render_width > 0.0
        && lb.render_height > 0.0
    {
        visited.remove(occ_id);
        return Some((lb.render_x, lb.render_y, lb.render_width, lb.render_height));
    }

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

    let clamp_ext = |r: f32, other: f32, edge: f32| -> f32 {
        let max_shoulder = (edge - other).max(r);
        (r * ext_factor).min(max_shoulder).min(edge * 0.5)
    };

    let tl_x = clamp_ext(tl, tr, w);
    let tr_x = clamp_ext(tr, tl, w);
    let tr_y = clamp_ext(tr, br, h);
    let br_y = clamp_ext(br, tr, h);
    let br_x = clamp_ext(br, bl, w);
    let bl_x = clamp_ext(bl, br, w);
    let bl_y = clamp_ext(bl, tl, h);
    let tl_y = clamp_ext(tl, bl, h);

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

fn gaussian_blur_rgba_f32(
    buf: &mut [[f32; 4]],
    width: u32,
    height: u32,
    sigma: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    if !sigma.is_finite() || sigma <= 0.05 {
        return Ok(());
    }
    let radius = (sigma * 3.0).ceil().min(256.0) as usize;
    if radius == 0 {
        return Ok(());
    }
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
    let w = width as usize;
    let h = height as usize;
    let len = w.saturating_mul(h);
    if buf.len() != len || w == 0 || h == 0 {
        return Ok(());
    }
    let byte_len = len.saturating_mul(std::mem::size_of::<[f32; 4]>());
    let _tmp_res = budget.try_reserve(byte_len)?;
    let mut tmp = vec![[0.0_f32; 4]; len];
    let r_isize = radius as isize;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0_f32; 4];
            for (ki, &weight) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - r_isize).clamp(0, w as isize - 1) as usize;
                let px = buf[row + sx];
                acc[0] += px[0] * weight;
                acc[1] += px[1] * weight;
                acc[2] += px[2] * weight;
                acc[3] += px[3] * weight;
            }
            tmp[row + x] = acc;
        }
    }

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0_f32; 4];
            for (ki, &weight) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - r_isize).clamp(0, h as isize - 1) as usize;
                let px = tmp[sy * w + x];
                acc[0] += px[0] * weight;
                acc[1] += px[1] * weight;
                acc[2] += px[2] * weight;
                acc[3] += px[3] * weight;
            }
            buf[row + x] = acc;
        }
    }
    Ok(())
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

pub(crate) fn rasterize_boolean_mask_coverage(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    abs_origin: (f32, f32),
    bounds: (f32, f32, f32, f32),
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(u32, u32, Vec<u8>)>> {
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
    let data = mask.data().to_vec();
    drop(mask);
    drop(mask_res);
    Ok(Some((px_w, px_h, data)))
}
