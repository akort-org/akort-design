pub mod paint;
pub mod pixel_diff;
pub mod svg_export;

pub use pixel_diff::{
    DefaultPixelComparator, DiffBounds, diff_rgba_with_bounds, diff_rgba_with_budget,
};
pub use svg_export::export_svg;

use std::collections::BTreeMap;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::fmt::Write as _;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    instance::Size as SkrifaSize,
    outline::{DrawSettings, OutlinePen},
};
use image::{ImageFormat, ImageReader};
use sha2::{Digest, Sha256};
use svgtypes::{PathParser, PathSegment as SvgPathSegment};
use tiny_skia::{
    BlendMode as SkiaBlendMode, ColorU8, FillRule, FilterQuality, IntRect, IntSize, Mask, MaskType,
    Paint as SkiaPaint, Path, PathBuilder, PathSegment, Pixmap, PixmapPaint, PremultipliedColorU8,
    Rect, Shader, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii,
    EffectKind, EllipseArc, FontFaceData, MaskKind, NodeId, NodeKind, NodeRecord, OccurrenceId,
    PageMeta, PaintKind, ResolvedView, RgbaImage, TextData, TextDecoration, TextStyle, Transform2D,
};
use crate::limits::{MAX_IMAGE_EDGE, MAX_PEAK_REQUEST_BYTES, MAX_RENDER_EDGE, MAX_RENDER_PIXELS};
use crate::traits::{AssetLookup, IconResolver, TextShaper};

pub const MAX_SURFACE_BYTES: usize = (MAX_RENDER_PIXELS as usize) * 4;
pub const MAX_DECODED_IMAGE_BUFFER_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
struct BudgetState {
    max_bytes: usize,
    current_bytes: AtomicUsize,
    peak_bytes: AtomicUsize,
}

#[derive(Debug, Clone)]
pub struct RequestMemoryBudget {
    inner: Arc<BudgetState>,
}

impl Default for RequestMemoryBudget {
    fn default() -> Self {
        Self::new(MAX_PEAK_REQUEST_BYTES)
    }
}

impl RequestMemoryBudget {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(BudgetState {
                max_bytes,
                current_bytes: AtomicUsize::new(0),
                peak_bytes: AtomicUsize::new(0),
            }),
        }
    }

    pub fn try_reserve(
        &self,
        limit_name: &'static str,
        bytes: usize,
    ) -> DesignResult<MemoryReservation> {
        let mut cur = self.inner.current_bytes.load(Ordering::Acquire);
        loop {
            let next = cur.checked_add(bytes);
            if next.is_none_or(|n| n > self.inner.max_bytes) {
                return Err(DesignError::LimitExceeded {
                    limit: limit_name,
                    actual: cur.saturating_add(bytes) as u64,
                    max: self.inner.max_bytes as u64,
                });
            }
            let next = next.unwrap_or(usize::MAX);
            match self.inner.current_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.inner.peak_bytes.fetch_max(next, Ordering::AcqRel);
                    return Ok(MemoryReservation {
                        inner: Arc::clone(&self.inner),
                        bytes,
                    });
                }
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn current_bytes(&self) -> usize {
        self.inner.current_bytes.load(Ordering::Acquire)
    }

    pub fn peak_bytes(&self) -> usize {
        self.inner.peak_bytes.load(Ordering::Acquire)
    }

    pub fn max_bytes(&self) -> usize {
        self.inner.max_bytes
    }
}

#[derive(Debug)]
pub struct MemoryReservation {
    inner: Arc<BudgetState>,
    bytes: usize,
}

impl MemoryReservation {
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        self.inner
            .current_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

pub(crate) fn alloc_budgeted_pixmap(
    budget: &RequestMemoryBudget,
    limit_name: &'static str,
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
    let reservation = budget.try_reserve(limit_name, bytes)?;
    let pixmap = Pixmap::new(width, height).ok_or_else(|| {
        DesignError::Render(format!("failed to allocate {width}x{height} pixmap"))
    })?;
    Ok((pixmap, reservation))
}

pub(crate) fn alloc_budgeted_mask(
    budget: &RequestMemoryBudget,
    limit_name: &'static str,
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
    let reservation = budget.try_reserve(limit_name, bytes)?;
    let mask = Mask::new(width, height)
        .ok_or_else(|| DesignError::Render(format!("failed to allocate {width}x{height} mask")))?;
    Ok((mask, reservation))
}

pub fn encode_rgba_png_deterministic(rgba: &RgbaImage) -> DesignResult<Vec<u8>> {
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
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, rgba.width, rgba.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Balanced);
        encoder.set_filter(png::Filter::Paeth);
        let mut writer = encoder
            .write_header()
            .map_err(|err| DesignError::Render(format!("png header encoding failed: {err}")))?;
        writer
            .write_image_data(&rgba.pixels)
            .map_err(|err| DesignError::Render(format!("png image encoding failed: {err}")))?;
        writer
            .finish()
            .map_err(|err| DesignError::Render(format!("png finish failed: {err}")))?;
    }
    Ok(out)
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

pub struct Rasterizer<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    assets: &'a dyn AssetLookup,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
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
        }
    }

    pub fn render_node(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        if let Some(page) = self.doc.pages.iter().find(|p| &p.id == node_id) {
            return self.render_page_inner(page, opts);
        }

        let root_occ = OccurrenceId::new(node_id.as_str());
        let root_node = resolve_occurrence_node(self.doc, self.resolved, &root_occ, node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
        let (origin_x, origin_y, w, h) =
            resolve_occurrence_box(self.resolved, &root_occ, root_node, None);
        let (px_w, px_h, scale) = compute_surface_size(w.max(1.0), h.max(1.0), opts)?;

        let (mut canvas, _canvas_res) =
            alloc_budgeted_pixmap(&opts.budget, "render_surface", px_w, px_h)?;
        if let Some(bg) = opts.background {
            canvas.fill(paint::color_to_skia(bg, 1.0));
        }

        let mut session = RenderSession::new(self, opts.budget.clone(), scale);
        let root_ts = Transform::from_scale(scale, scale);
        session.render_occurrence(
            &mut canvas,
            &root_occ,
            node_id,
            root_ts,
            (origin_x, origin_y),
            true,
            None,
        )?;
        let diagnostics = std::mem::take(&mut session.diagnostics);
        drop(session);

        finalize_raster_output(canvas, scale, diagnostics)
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

    pub fn render_artboards(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<Vec<(NodeId, RasterOutput)>> {
        let page = self
            .doc
            .pages
            .iter()
            .find(|p| &p.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;
        let mut results = Vec::new();
        for child_id in &page.root_children {
            let output = self.render_node(child_id, opts)?;
            results.push((child_id.clone(), output));
        }
        Ok(results)
    }

    fn render_page_inner(
        &self,
        page: &PageMeta,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for child_id in &page.root_children {
            let occ = OccurrenceId::new(child_id.as_str());
            if let Some(node) = resolve_occurrence_node(self.doc, self.resolved, &occ, child_id)
                && node.visible
            {
                let (x, y, w, h) = resolve_occurrence_box(self.resolved, &occ, node, None);
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + w);
                max_y = max_y.max(y + h);
            }
        }

        let (origin_x, origin_y, base_w, base_h) =
            if min_x.is_finite() && max_x > min_x && max_y > min_y {
                (
                    min_x,
                    min_y,
                    (max_x - min_x).max(1.0),
                    (max_y - min_y).max(1.0),
                )
            } else {
                (0.0, 0.0, 1.0, 1.0)
            };

        let (px_w, px_h, scale) = compute_surface_size(base_w, base_h, opts)?;
        let (mut canvas, _canvas_res) =
            alloc_budgeted_pixmap(&opts.budget, "render_surface", px_w, px_h)?;
        if let Some(bg) = opts.background.or(page.background) {
            canvas.fill(paint::color_to_skia(bg, 1.0));
        }

        let mut session = RenderSession::new(self, opts.budget.clone(), scale);
        let root_ts = Transform::from_scale(scale, scale);
        for child_id in &page.root_children {
            let occ = OccurrenceId::new(child_id.as_str());
            session.render_occurrence(
                &mut canvas,
                &occ,
                child_id,
                root_ts,
                (origin_x, origin_y),
                false,
                None,
            )?;
        }
        let diagnostics = std::mem::take(&mut session.diagnostics);
        drop(session);

        finalize_raster_output(canvas, scale, diagnostics)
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
    scale_applied: f32,
    diagnostics: Vec<CapabilityDiagnostic>,
) -> DesignResult<RasterOutput> {
    let width = canvas.width();
    let height = canvas.height();
    let pixels = canvas.take_demultiplied();
    let image = RgbaImage {
        width,
        height,
        pixels,
    };
    let png_bytes = encode_rgba_png_deterministic(&image)?;
    let png_sha256 = hex::encode(Sha256::digest(&png_bytes));
    Ok(RasterOutput {
        image,
        png_bytes,
        png_sha256,
        scale_applied,
        diagnostics,
    })
}

struct RenderSession<'a> {
    rasterizer: &'a Rasterizer<'a>,
    budget: RequestMemoryBudget,
    scale: f32,
    retained_fonts: BTreeMap<String, (FontFaceData, MemoryReservation)>,
    decoded_images: BTreeMap<String, (Pixmap, MemoryReservation)>,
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
            diagnostics: Vec::new(),
        }
    }

    fn ensure_font_retained(&mut self, face_id: &str) -> DesignResult<bool> {
        if self.retained_fonts.contains_key(face_id) {
            return Ok(true);
        }
        let Some(face) = self.rasterizer.shaper.font_face(face_id) else {
            return Ok(false);
        };
        let res = self
            .budget
            .try_reserve("retained_font_face_bytes", face.bytes.len())?;
        self.retained_fonts.insert(face_id.to_owned(), (face, res));
        Ok(true)
    }

    fn ensure_image_decoded(&mut self, asset_hash: &str, node_id: &str) -> DesignResult<()> {
        if self.decoded_images.contains_key(asset_hash) {
            return Ok(());
        }
        let Some(bytes) = self.rasterizer.assets.get_asset(asset_hash) else {
            return Ok(());
        };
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

        let (w, h) = reader
            .into_dimensions()
            .map_err(|err| DesignError::Render(format!("image header decode failed: {err}")))?;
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
        if decoded_bytes > MAX_DECODED_IMAGE_BUFFER_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_DECODED_IMAGE_BUFFER_BYTES",
                actual: decoded_bytes as u64,
                max: MAX_DECODED_IMAGE_BUFFER_BYTES as u64,
            });
        }
        let res = self
            .budget
            .try_reserve("decoded_image_buffer", decoded_bytes)?;

        let decoded = ImageReader::with_format(Cursor::new(bytes), format)
            .decode()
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
        self.decoded_images
            .insert(asset_hash.to_owned(), (pixmap, res));
        Ok(())
    }

    fn preload_node_images(&mut self, node: &NodeRecord) -> DesignResult<()> {
        let mut hashes: Vec<String> = Vec::new();
        for fill in &node.fills {
            if !fill.visible {
                continue;
            }
            match &fill.kind {
                PaintKind::Image { asset_hash, .. } => hashes.push(asset_hash.clone()),
                PaintKind::Video {
                    poster_hash: Some(hash),
                    ..
                } => hashes.push(hash.clone()),
                _ => {}
            }
        }
        for stroke in &node.strokes {
            if !stroke.paint.visible {
                continue;
            }
            match &stroke.paint.kind {
                PaintKind::Image { asset_hash, .. } => hashes.push(asset_hash.clone()),
                PaintKind::Video {
                    poster_hash: Some(hash),
                    ..
                } => hashes.push(hash.clone()),
                _ => {}
            }
        }
        if let Some(asset_hash) = &node.image_asset {
            hashes.push(asset_hash.clone());
        }
        for hash in hashes {
            self.ensure_image_decoded(&hash, node.id.as_str())?;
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
        parent_origin: (f32, f32),
        is_root: bool,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let Some(node) = resolve_occurrence_node(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ_id,
            source_id,
        ) else {
            return Ok(());
        };
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }

        let (abs_x, abs_y, w, h) =
            resolve_occurrence_box(self.rasterizer.resolved, occ_id, node, Some(parent_origin));
        let local_x = if is_root {
            0.0
        } else {
            abs_x - parent_origin.0
        };
        let local_y = if is_root {
            0.0
        } else {
            abs_y - parent_origin.1
        };
        let node_local_ts = build_node_local_transform(local_x, local_y, w, h, node, is_root);
        let world_ts = parent_ts.pre_concat(node_local_ts);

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

        let has_children = !node.children.is_empty()
            || self
                .rasterizer
                .resolved
                .instances
                .get(occ_id)
                .is_some_and(|i| !i.children.is_empty());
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
                occ_id,
                node,
                world_ts,
                (abs_x, abs_y),
                w,
                h,
                clip_mask,
            );
        }

        // BackgroundBlur must sample the parent target backdrop before isolated compositing.
        self.apply_background_blurs(target, node, w, h, world_ts, clip_mask)?;

        let (mut layer, _layer_res) = alloc_budgeted_pixmap(
            &self.budget,
            "isolated_layer_surface",
            target.width(),
            target.height(),
        )?;
        self.render_node_content_without_bg_blur(
            &mut layer,
            occ_id,
            node,
            world_ts,
            (abs_x, abs_y),
            w,
            h,
            None,
        )?;

        if let Some(radius) = layer_blur_radius {
            let sigma = radius * self.scale * 0.5;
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
        node: &NodeRecord,
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        self.apply_background_blurs(target, node, w, h, world_ts, clip_mask)?;
        self.render_node_content_without_bg_blur(
            target, occ_id, node, world_ts, abs_origin, w, h, clip_mask,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node_content_without_bg_blur(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        node: &NodeRecord,
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        self.preload_node_images(node)?;

        if node.kind == NodeKind::BooleanOperation {
            return self.render_boolean_operation(
                target, occ_id, node, world_ts, abs_origin, w, h, clip_mask,
            );
        }

        let shape_path = build_node_path(node, w, h);
        let fill_rule = resolve_fill_rule(node);

        if let Some(path) = &shape_path {
            self.apply_drop_shadows(target, node, path, fill_rule, world_ts, clip_mask)?;
        }

        match node.kind {
            NodeKind::Text => {
                if let Some(text) = &node.text {
                    self.render_text(target, node, text, w, h, world_ts, clip_mask)?;
                }
            }
            NodeKind::TextPath => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "TextPathFallback".to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message: "TextPath rendered using linear text fallback".to_owned(),
                });
                if let Some(text) = &node.text {
                    self.render_text(target, node, text, w, h, world_ts, clip_mask)?;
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
                    self.apply_inner_shadows(target, node, path, fill_rule, world_ts, clip_mask)?;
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

        let mut children =
            resolve_child_occurrences(self.rasterizer.doc, self.rasterizer.resolved, occ_id, node);
        if children.is_empty() {
            return Ok(());
        }
        if node
            .auto_layout
            .as_ref()
            .is_some_and(|al| al.reverse_z_index)
        {
            children.reverse();
        }

        let own_clip = if node.clips_content
            && let Some(path) = &shape_path
        {
            let (mut mask, res) = alloc_budgeted_mask(
                &self.budget,
                "clips_content_mask",
                target.width(),
                target.height(),
            )?;
            mask.fill_path(path, fill_rule, true, world_ts);
            if let Some(parent_mask) = clip_mask {
                intersect_mask_in_place(&mut mask, parent_mask);
            }
            Some((mask, res))
        } else {
            None
        };
        let active_clip = own_clip.as_ref().map_or(clip_mask, |(m, _)| Some(m));

        self.render_children_with_masks(target, &children, world_ts, abs_origin, active_clip)
    }

    fn render_children_with_masks(
        &mut self,
        target: &mut Pixmap,
        ordered: &[(OccurrenceId, NodeId)],
        parent_ts: Transform,
        parent_origin: (f32, f32),
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let mut idx = 0;
        while idx < ordered.len() {
            let (ref child_occ, ref child_src) = ordered[idx];
            let Some(child_node) = resolve_occurrence_node(
                self.rasterizer.doc,
                self.rasterizer.resolved,
                child_occ,
                child_src,
            ) else {
                idx += 1;
                continue;
            };
            if !child_node.visible || child_node.opacity <= 0.0 {
                idx += 1;
                continue;
            }
            if child_node.is_mask {
                let (mut sib_mask, _mask_res) = self.build_sibling_mask(
                    child_occ,
                    child_src,
                    child_node,
                    parent_ts,
                    parent_origin,
                    target.width(),
                    target.height(),
                )?;
                if let Some(parent_clip) = clip_mask {
                    intersect_mask_in_place(&mut sib_mask, parent_clip);
                }

                let (mut masked_group, _group_res) = alloc_budgeted_pixmap(
                    &self.budget,
                    "masked_siblings_surface",
                    target.width(),
                    target.height(),
                )?;
                idx += 1;
                while idx < ordered.len() {
                    let (ref next_occ, ref next_src) = ordered[idx];
                    let next_is_mask = resolve_occurrence_node(
                        self.rasterizer.doc,
                        self.rasterizer.resolved,
                        next_occ,
                        next_src,
                    )
                    .is_some_and(|n| n.visible && n.is_mask);
                    if next_is_mask {
                        break;
                    }
                    self.render_occurrence(
                        &mut masked_group,
                        next_occ,
                        next_src,
                        parent_ts,
                        parent_origin,
                        false,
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
            self.render_occurrence(
                target,
                child_occ,
                child_src,
                parent_ts,
                parent_origin,
                false,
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
        parent_origin: (f32, f32),
        width: u32,
        height: u32,
    ) -> DesignResult<(Mask, MemoryReservation)> {
        let mask_kind = mask_node.mask_kind.unwrap_or(MaskKind::Alpha);
        if mask_kind == MaskKind::Vector {
            let (mut mask, res) =
                alloc_budgeted_mask(&self.budget, "sibling_vector_mask", width, height)?;
            let (abs_x, abs_y, w, h) = resolve_occurrence_box(
                self.rasterizer.resolved,
                mask_occ,
                mask_node,
                Some(parent_origin),
            );
            let local_ts = build_node_local_transform(
                abs_x - parent_origin.0,
                abs_y - parent_origin.1,
                w,
                h,
                mask_node,
                false,
            );
            let world_ts = parent_ts.pre_concat(local_ts);
            if let Some(path) = build_node_path(mask_node, w, h) {
                mask.fill_path(&path, resolve_fill_rule(mask_node), true, world_ts);
            }
            return Ok((mask, res));
        }

        let (mut mask_pix, _pix_res) =
            alloc_budgeted_pixmap(&self.budget, "sibling_mask_surface", width, height)?;
        self.render_occurrence(
            &mut mask_pix,
            mask_occ,
            mask_src,
            parent_ts,
            parent_origin,
            false,
            None,
        )?;
        let mask_type = match mask_kind {
            MaskKind::Luminance => MaskType::Luminance,
            MaskKind::Alpha | MaskKind::Vector => MaskType::Alpha,
        };
        let mask_bytes = (width as usize).saturating_mul(height as usize);
        let mask_res = self.budget.try_reserve("sibling_alpha_mask", mask_bytes)?;
        let mask = Mask::from_pixmap(mask_pix.as_ref(), mask_type);
        Ok((mask, mask_res))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_boolean_operation(
        &mut self,
        target: &mut Pixmap,
        occ_id: &OccurrenceId,
        node: &NodeRecord,
        world_ts: Transform,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let children =
            resolve_child_occurrences(self.rasterizer.doc, self.rasterizer.resolved, occ_id, node);
        if children.is_empty() {
            return Ok(());
        }
        let op = node.boolean_op.unwrap_or(BooleanOp::Union);
        let cw = target.width();
        let ch = target.height();
        let (mut acc_mask, _acc_res) =
            alloc_budgeted_mask(&self.budget, "boolean_acc_mask", cw, ch)?;
        let mut has_first = false;

        for (child_occ, child_src) in &children {
            let Some(child_node) = resolve_occurrence_node(
                self.rasterizer.doc,
                self.rasterizer.resolved,
                child_occ,
                child_src,
            ) else {
                continue;
            };
            if !child_node.visible {
                continue;
            }
            let (cx, cy, cw_node, ch_node) = resolve_occurrence_box(
                self.rasterizer.resolved,
                child_occ,
                child_node,
                Some(abs_origin),
            );
            let local_ts = build_node_local_transform(
                cx - abs_origin.0,
                cy - abs_origin.1,
                cw_node,
                ch_node,
                child_node,
                false,
            );
            let child_ts = world_ts.pre_concat(local_ts);
            let Some(child_path) = build_node_path(child_node, cw_node, ch_node) else {
                continue;
            };
            let rule = resolve_fill_rule(child_node);

            if !has_first {
                acc_mask.fill_path(&child_path, rule, true, child_ts);
                has_first = true;
            } else {
                let (mut rhs_mask, _rhs_res) =
                    alloc_budgeted_mask(&self.budget, "boolean_rhs_mask", cw, ch)?;
                rhs_mask.fill_path(&child_path, rule, true, child_ts);
                for (a, &b) in acc_mask.data_mut().iter_mut().zip(rhs_mask.data().iter()) {
                    let av = u16::from(*a);
                    let bv = u16::from(b);
                    *a = match op {
                        BooleanOp::Union => (255 - ((255 - av) * (255 - bv) + 127) / 255) as u8,
                        BooleanOp::Subtract => ((av * (255 - bv) + 127) / 255) as u8,
                        BooleanOp::Intersect => ((av * bv + 127) / 255) as u8,
                        BooleanOp::Exclude => {
                            ((av * (255 - bv) + bv * (255 - av) + 127) / 255).min(255) as u8
                        }
                    };
                }
            }
        }
        if !has_first {
            return Ok(());
        }
        if let Some(parent_clip) = clip_mask {
            intersect_mask_in_place(&mut acc_mask, parent_clip);
        }

        let Some(full_rect) = Rect::from_xywh(0.0, 0.0, w.max(1.0), h.max(1.0)) else {
            return Ok(());
        };
        let rect_path = PathBuilder::from_rect(full_rect);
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
                path: &rect_path,
                fill_rule: FillRule::Winding,
                transform: world_ts,
                node_w: w,
                node_h: h,
                clip_mask: Some(&acc_mask),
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
        Ok(())
    }

    fn apply_drop_shadows(
        &self,
        target: &mut Pixmap,
        node: &NodeRecord,
        path: &Path,
        fill_rule: FillRule,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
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

            let (mut shadow_mask, _sm_res) =
                alloc_budgeted_mask(&self.budget, "drop_shadow_mask", rw, rh)?;
            let shifted_ts = world_ts.post_translate(ox - min_x as f32, oy - min_y as f32);
            shadow_mask.fill_path(path, fill_rule, true, shifted_ts);

            if spread_px != 0 {
                paint::dilate_or_erode_alpha(
                    shadow_mask.data_mut(),
                    rw,
                    rh,
                    spread_px,
                    &self.budget,
                )?;
            }
            if sigma > 0.05 {
                paint::gaussian_blur_alpha(shadow_mask.data_mut(), rw, rh, sigma, &self.budget)?;
            }

            if !show_shadow_behind_node {
                let (mut node_mask, _nm_res) =
                    alloc_budgeted_mask(&self.budget, "drop_shadow_knockout_mask", rw, rh)?;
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

            let (mut shadow_pix, _sp_res) =
                alloc_budgeted_pixmap(&self.budget, "drop_shadow_surface", rw, rh)?;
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

    fn apply_inner_shadows(
        &self,
        target: &mut Pixmap,
        node: &NodeRecord,
        path: &Path,
        fill_rule: FillRule,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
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

            let (mut shape_mask, _sm_res) =
                alloc_budgeted_mask(&self.budget, "inner_shadow_shape_mask", rw, rh)?;
            let base_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
            shape_mask.fill_path(path, fill_rule, true, base_ts);

            let (mut inv_mask, _im_res) =
                alloc_budgeted_mask(&self.budget, "inner_shadow_inv_mask", rw, rh)?;
            let shifted_ts = world_ts.post_translate(ox - min_x as f32, oy - min_y as f32);
            inv_mask.fill_path(path, fill_rule, true, shifted_ts);
            inv_mask.invert();

            if spread_px != 0 {
                paint::dilate_or_erode_alpha(inv_mask.data_mut(), rw, rh, spread_px, &self.budget)?;
            }
            if sigma > 0.05 {
                paint::gaussian_blur_alpha(inv_mask.data_mut(), rw, rh, sigma, &self.budget)?;
            }
            intersect_mask_in_place(&mut inv_mask, &shape_mask);

            let (mut shadow_pix, _sp_res) =
                alloc_budgeted_pixmap(&self.budget, "inner_shadow_surface", rw, rh)?;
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
        &self,
        target: &mut Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let Some(path) = build_node_path(node, w, h) else {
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
            let _backdrop_res = self
                .budget
                .try_reserve("background_blur_backdrop", backdrop_bytes)?;
            let Some(mut backdrop) = target.clone_rect(rect) else {
                continue;
            };

            paint::gaussian_blur_pixmap(&mut backdrop, sigma, &self.budget)?;

            let (mut shape_mask, _mask_res) =
                alloc_budgeted_mask(&self.budget, "background_blur_mask", rw, rh)?;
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
        let shaped = self.rasterizer.shaper.shape_text(
            text,
            (w > 0.0).then_some(w),
            (h > 0.0).then_some(h),
        )?;
        let default_color = resolve_default_text_color(node, text);

        for run in &shaped.runs {
            if run.glyphs.is_empty() || run.font_size <= 0.0 {
                continue;
            }
            if !self.ensure_font_retained(&run.face_id)? {
                continue;
            }
            let Some((face_data, _)) = self.retained_fonts.get(&run.face_id) else {
                continue;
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
                let run_style = run_style_for_cluster(text, glyph.cluster as usize);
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
                    }
                }

                let deco = run_style.map_or(text.default_style.decoration, |s| s.decoration);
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
        Ok(())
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

        let (mut scratch, _res) = alloc_budgeted_pixmap(
            &self.budget,
            "icon_scratch_surface",
            target.width(),
            target.height(),
        )?;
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

fn intersect_mask_in_place(dst: &mut Mask, other: &Mask) {
    if dst.width() != other.width() || dst.height() != other.height() {
        return;
    }
    for (a, &b) in dst.data_mut().iter_mut().zip(other.data().iter()) {
        *a = ((u16::from(*a) * u16::from(b) + 127) / 255) as u8;
    }
}

fn resolve_fill_rule(node: &NodeRecord) -> FillRule {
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

fn resolve_default_text_color(node: &NodeRecord, text: &TextData) -> ColorRgba {
    text.default_style
        .color
        .or_else(|| first_solid_fill_color(node))
        .unwrap_or_default()
}

fn run_style_for_cluster(text: &TextData, cluster: usize) -> Option<&TextStyle> {
    text.runs
        .iter()
        .find(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}

pub(crate) fn tint_svg_current_color(svg: &str, color: ColorRgba) -> String {
    let hex = color.to_hex_string();
    svg.replace("currentColor", &hex)
}

pub(crate) fn transform2d_to_skia(t: Transform2D) -> Transform {
    Transform::from_row(t.m00, t.m10, t.m01, t.m11, t.m02, t.m12)
}

fn build_node_local_transform(
    local_x: f32,
    local_y: f32,
    w: f32,
    h: f32,
    node: &NodeRecord,
    is_root: bool,
) -> Transform {
    let mut ts = if is_root {
        Transform::identity()
    } else {
        let raw = node.transform;
        let has_linear_matrix = (raw.m00 - 1.0).abs() > 1e-4
            || raw.m01.abs() > 1e-4
            || raw.m10.abs() > 1e-4
            || (raw.m11 - 1.0).abs() > 1e-4;
        if has_linear_matrix {
            Transform::from_row(raw.m00, raw.m10, raw.m01, raw.m11, local_x, local_y)
        } else {
            Transform::from_translate(local_x, local_y)
        }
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

pub(crate) fn resolve_occurrence_node<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
) -> Option<&'a NodeRecord> {
    resolved
        .instances
        .get(occ_id)
        .map(|inst| &inst.effective_node)
        .or_else(|| doc.nodes.get(source_id))
}

pub(crate) fn resolve_occurrence_box(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    parent_origin: Option<(f32, f32)>,
) -> (f32, f32, f32, f32) {
    let direct_occ = OccurrenceId::new(node.id.as_str());
    if let Some(lb) = resolved
        .layout
        .get(occ_id)
        .or_else(|| resolved.layout.get(&direct_occ))
    {
        let w = if lb.width > 0.0 { lb.width } else { node.width };
        let h = if lb.height > 0.0 {
            lb.height
        } else {
            node.height
        };
        return (lb.x, lb.y, w, h);
    }
    let (px, py) = parent_origin.unwrap_or((0.0, 0.0));
    (
        px + node.transform.m02,
        py + node.transform.m12,
        node.width,
        node.height,
    )
}

pub(crate) fn resolve_child_occurrences(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
) -> Vec<(OccurrenceId, NodeId)> {
    if let Some(inst) = resolved.instances.get(occ_id) {
        return inst
            .children
            .iter()
            .map(|child_occ| {
                let src = resolved
                    .instances
                    .get(child_occ)
                    .map(|e| e.source_node_id.clone())
                    .unwrap_or_else(|| NodeId::new(child_occ.as_str()));
                (child_occ.clone(), src)
            })
            .collect();
    }
    node.children
        .iter()
        .map(|child_id| {
            let direct = OccurrenceId::new(child_id.as_str());
            let scoped = occ_id.child(child_id.as_str());
            let child_occ = if resolved.instances.contains_key(&scoped)
                || resolved.layout.contains_key(&scoped)
            {
                scoped
            } else if resolved.instances.contains_key(&direct)
                || resolved.layout.contains_key(&direct)
                || doc.nodes.contains_key(child_id)
            {
                direct
            } else {
                scoped
            };
            (child_occ, child_id.clone())
        })
        .collect()
}

pub(crate) fn build_node_path(node: &NodeRecord, w: f32, h: f32) -> Option<Path> {
    match node.kind {
        NodeKind::Document | NodeKind::Canvas | NodeKind::Group => {
            if w > 0.0 && h > 0.0 {
                Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect)
            } else {
                None
            }
        }
        NodeKind::Frame
        | NodeKind::Section
        | NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Image => {
            build_rounded_rect_path(w, h, node.corner_radii, node.corner_smoothing)
        }
        NodeKind::Ellipse => build_ellipse_path(w, h, node.ellipse_arc),
        NodeKind::Line => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, 0.0);
            pb.line_to(w, h);
            pb.finish()
        }
        NodeKind::Polygon => build_polygon_path(w, h, node.polygon_sides.unwrap_or(3)),
        NodeKind::Star => build_star_path(
            w,
            h,
            node.polygon_sides.unwrap_or(5),
            node.star_inner_radius.unwrap_or(0.382),
        ),
        NodeKind::Vector => node
            .vector
            .as_ref()
            .and_then(|v| build_vector_path(&v.path_commands)),
        NodeKind::BooleanOperation | NodeKind::Text | NodeKind::TextPath | NodeKind::Icon => None,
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

pub(crate) fn build_polygon_path(w: f32, h: f32, sides: u32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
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
    pb.finish()
}

pub(crate) fn build_star_path(w: f32, h: f32, points: u32, inner_ratio: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let points = points.max(3);
    let inner = inner_ratio.clamp(0.01, 1.0);
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = rx;
    let cy = ry;
    let total = points * 2;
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
    pb.finish()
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
