//! Headless 2D rasterizer, SVG exporter, and pixel-diff engine.
//!
//! Renders resolved pages, artboards, and standalone nodes to deterministic RGBA/PNG via
//! [`Rasterizer`] and [`RasterOptions`], exports vector SVG via [`export_svg`] /
//! [`export_svg_with_budget`], and compares RGBA images via [`DefaultPixelComparator`] and
//! [`diff_rgba_with_bounds`]. CPU rendering caps surfaces at
//! [`crate::limits::MAX_CPU_RENDER_PIXELS`] (33,554,432 px); GPU rendering (enabled by the
//! `gpu` crate feature on native targets) caps at [`crate::limits::MAX_RENDER_PIXELS`]
//! (67,108,864 px), and both cap edges at [`crate::limits::MAX_RENDER_EDGE`] (16,384 px).
//! Under [`RenderBackend::Auto`], GPU unavailability or runtime failure falls back to CPU
//! only if the surface fits CPU pixel limits and records a `"GpuFallbackToCpu"` diagnostic
//! (see [`gpu_fallback_diag`]); [`RenderBackend::Gpu`] fails loudly when unavailable.

pub(crate) mod boolean_operands;
pub(crate) mod boolean_outline;
pub(crate) mod corner_radii;
pub(crate) mod cpu;
pub mod display_list;
pub mod exact;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod paint;
pub mod pixel_diff;
pub mod svg_export;

mod coverage;
mod drawn_bounds;
mod effects;
mod geometry;
mod hairline;
pub(crate) mod halo;
mod layer_bounds;
mod masks;
mod outline;
pub(crate) mod pattern_picture;
mod polygons;
mod raster_shadow;
pub(crate) mod shadow_box;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod shadow_box_tests;
pub(crate) mod side_strokes;
mod supersample;
mod surface;
mod transforms;
pub(crate) mod vector_outline;

pub use crate::ir::{
    BlurKernel, BlurLook, EmojiSource, FigmaRounding, RenderBackend, ResolvedRenderBackend,
    gpu_fallback_diag,
};
pub use crate::limits::{MemoryReservation, RequestMemoryBudget};
pub(crate) use geometry::{
    build_node_path, build_rounded_rect_path, build_vector_path, build_vector_path_checked,
    line_stroke_ends, path_to_svg_d, size_is_resized,
};
pub(crate) use masks::{BooleanMaskEval, is_active_sibling_mask, rasterize_boolean_mask_coverage};
pub use pixel_diff::{
    DefaultPixelComparator, DiffBounds, diff_rgba_with_bounds, diff_rgba_with_bounds_precharged,
    diff_rgba_with_budget,
};
pub use surface::{
    MAX_DECODED_IMAGE_BUFFER_BYTES, MAX_SURFACE_BYTES, encode_rgba_png_deterministic,
    encode_rgba_png_deterministic_budgeted,
};
pub(crate) use surface::{PixelLimit, alloc_budgeted_mask, alloc_budgeted_pixmap};
pub use svg_export::{SvgExportOutput, export_svg, export_svg_with_assets, export_svg_with_budget};
use transforms::StandaloneTarget;
pub(crate) use transforms::{
    build_node_local_transform, compute_page_crop_bounds, covers_masked_siblings,
    resolve_occurrence_box, resolve_standalone_target, transform2d_to_affine, transform2d_to_skia,
};

#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
use sha2::{Digest, Sha256};
use tiny_skia::FillRule;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, CapabilityDiagnostic, ColorRgba, NodeId, NodeRecord, OccurrenceId,
    PageMeta, Paint, PaintKind, PositionedGlyph, PreparedRenderData, ResolvedView, RgbaImage,
    ShapedGlyphRun, ShapedText, TextData, TextPaintSource, TextStyle, Transform2D, VariableValue,
    node_text_paint_source,
};
use crate::layout::resolve_root_occurrence;
use crate::limits::{DesignLimits, ReservationHandle};
use crate::traits::{AssetLookup, IconResolver, TextShaper};
use crate::variables::resolve::{normalize_token_key, resolve_alias_target};

use display_list::DisplayList;

/// Configuration for [`Rasterizer`] node, page, and artboard renders.
#[derive(Debug, Clone)]
pub struct RasterOptions {
    /// Positive finite pixel scale factor (default `1.0`).
    pub scale: f32,
    /// Optional maximum output width/height in pixels; downscales proportionally if exceeded.
    pub max_edge: Option<u32>,
    /// Optional solid canvas background override (pages fall back to `PageMeta::background`).
    pub background: Option<ColorRgba>,
    /// Shared per-request memory budget charged for surfaces, display lists, and PNG encoding.
    pub budget: RequestMemoryBudget,
    /// Backend selection: [`RenderBackend::Cpu`] (default), [`RenderBackend::Auto`], or [`RenderBackend::Gpu`].
    pub backend: RenderBackend,
    /// Surface-size rounding mode ([`FigmaRounding::Export`] by default).
    pub rounding: FigmaRounding,
    /// Blur kernel and dither selection ([`BlurLook::DEFAULT`] by default).
    pub look: BlurLook,
    /// Color emoji font selection ([`EmojiSource::Auto`] by default).
    pub emoji: EmojiSource,
    /// Extra font directories searched ahead of `OPENPENCIL_FONT_DIRS` for emoji lookup.
    pub font_dirs: Vec<std::path::PathBuf>,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            scale: 1.0,
            max_edge: None,
            background: None,
            budget: RequestMemoryBudget::default(),
            backend: RenderBackend::Cpu,
            rounding: FigmaRounding::DEFAULT,
            look: BlurLook::DEFAULT,
            emoji: EmojiSource::Auto,
            font_dirs: Vec::new(),
        }
    }
}

/// Rasterized RGBA buffer, deterministic PNG bytes, diagnostics, and budget guard.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterOutput {
    /// Unpremultiplied 8-bit RGBA image buffer (`width * height * 4` bytes).
    pub image: RgbaImage,
    /// Deterministically encoded PNG representation of `image`.
    pub png_bytes: Vec<u8>,
    /// Lowercase hex SHA-256 digest of `png_bytes`.
    pub png_sha256: String,
    /// Effective scale factor applied after any `max_edge` clamp.
    pub scale_applied: f32,
    /// Deduplicated capability and backend-fallback diagnostics emitted during rendering.
    pub diagnostics: Vec<CapabilityDiagnostic>,
    /// Concrete backend ([`ResolvedRenderBackend::Cpu`] or [`ResolvedRenderBackend::Gpu`]) that produced `image`.
    pub backend_used: ResolvedRenderBackend,
    /// RAII reservation tracking `png_bytes` in the request memory budget.
    pub budget_guard: ReservationHandle,
}

const GPU_UNAVAILABLE: Option<&str> = if cfg!(not(feature = "gpu")) {
    Some("GPU backend requires the `gpu` crate feature")
} else if cfg!(target_arch = "wasm32") {
    Some("blocking GPU rendering is unavailable on wasm32; use `WasmGpuRenderer`")
} else {
    None
};

/// What a picture for `backend` must keep to, before it is known whether a GPU fails.
pub(crate) fn pixel_limit(backend: RenderBackend) -> PixelLimit {
    if backend == RenderBackend::Cpu || GPU_UNAVAILABLE.is_some() {
        PixelLimit::CPU
    } else {
        PixelLimit::GPU
    }
}

/// Whether the CPU may draw a picture that the GPU failed to draw; the error names both limits.
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
fn ensure_cpu_can_replace_gpu(size: [u32; 2], failed: &DesignError) -> DesignResult<()> {
    if PixelLimit::CPU.check(size).is_ok() {
        return Ok(());
    }
    let ([width, height], [cpu, gpu]) = (size, [PixelLimit::CPU, PixelLimit::GPU]);
    Err(DesignError::Render(format!(
        "the GPU failed to draw {width}x{height} px ({failed}), and that is too large for the CPU: {} is {}, {} is {}",
        cpu.name, cpu.max, gpu.name, gpu.max
    )))
}

fn ensure_backend_available(backend: RenderBackend) -> DesignResult<()> {
    match GPU_UNAVAILABLE {
        Some(reason) if backend == RenderBackend::Gpu => {
            Err(DesignError::UnsupportedFeature(reason.to_owned()))
        }
        _ => Ok(()),
    }
}

/// Single root artboard output yielded by [`Rasterizer::render_artboards_streaming`].
#[derive(Debug)]
pub struct ArtboardRender {
    node_id: NodeId,
    output: RasterOutput,
}

impl ArtboardRender {
    /// Returns the rendered artboard's [`NodeId`].
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    /// Returns the rendered [`RasterOutput`] for this artboard.
    pub fn output(&self) -> &RasterOutput {
        &self.output
    }

    pub(crate) fn into_parts(self) -> (NodeId, RasterOutput) {
        (self.node_id, self.output)
    }
}

/// Headless 2D renderer over a resolved [`AkDesignDocument`] and [`ResolvedView`].
pub struct Rasterizer<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    assets: &'a dyn AssetLookup,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
    prepared: Option<&'a PreparedRenderData>,
    cosmic_shaper: Option<&'a crate::text_icons::CosmicTextShaper>,
    limits: DesignLimits,
}

impl<'a> Rasterizer<'a> {
    /// Creates a rasterizer using generic trait-object asset, text, and icon providers and default [`DesignLimits`].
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
            limits: DesignLimits::default(),
        }
    }

    /// Creates a rasterizer retaining direct access to [`crate::text_icons::CosmicTextShaper`] for glyph/font resolution.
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
            limits: DesignLimits::default(),
        }
    }

    /// Attaches pre-shaped [`PreparedRenderData`] so text runs reuse cached glyph layouts.
    pub fn with_prepared(mut self, prepared: &'a PreparedRenderData) -> Self {
        self.prepared = Some(prepared);
        self
    }

    /// Attaches a concrete [`crate::text_icons::CosmicTextShaper`] for font-face lookup.
    pub fn with_cosmic_shaper(mut self, shaper: &'a crate::text_icons::CosmicTextShaper) -> Self {
        self.cosmic_shaper = Some(shaper);
        self
    }

    /// Sets the [`DesignLimits`] enforced when decoding embedded image assets.
    pub fn with_limits(mut self, limits: DesignLimits) -> Self {
        self.limits = limits;
        self
    }

    pub(crate) fn record_inputs(
        &self,
        budget: RequestMemoryBudget,
    ) -> display_list::RecordInputs<'_> {
        let font_dirs = self.cosmic_shaper.map_or(
            &[][..],
            crate::text_icons::CosmicTextShaper::extra_font_dirs,
        );
        display_list::RecordInputs {
            doc: self.doc,
            resolved: self.resolved,
            shaper: self.shaper,
            icons: self.icons,
            prepared: self.prepared,
            cosmic_shaper: self.cosmic_shaper,
            limits: self.limits,
            budget,
            emoji: EmojiSource::Auto,
            font_dirs,
        }
    }

    pub(crate) fn record_inputs_for<'o>(
        &'o self,
        opts: &'o RasterOptions,
    ) -> display_list::RecordInputs<'o> {
        let font_dirs = if !opts.font_dirs.is_empty() {
            opts.font_dirs.as_slice()
        } else {
            self.cosmic_shaper.map_or(
                &[][..],
                crate::text_icons::CosmicTextShaper::extra_font_dirs,
            )
        };
        display_list::RecordInputs {
            emoji: opts.emoji.clone(),
            font_dirs,
            ..self.record_inputs(opts.budget.clone())
        }
    }

    /// Renders a page or standalone node to RGBA and deterministic PNG under `opts`.
    ///
    /// Under [`RenderBackend::Auto`], falls back to CPU with a `"GpuFallbackToCpu"` diagnostic if
    /// GPU is unavailable or fails and the surface fits [`crate::limits::MAX_CPU_RENDER_PIXELS`].
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `node_id` is absent, [`DesignError::UnsupportedFeature`]
    /// if [`RenderBackend::Gpu`] is requested without GPU support, [`DesignError::InvalidParams`]
    /// on invalid scale/bounds, [`DesignError::LimitExceeded`] on pixel/edge/budget caps, or
    /// [`DesignError::Render`] if GPU fails on a surface too large for CPU fallback.
    pub fn render_node(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        ensure_backend_available(opts.backend)?;
        if let Some(page) = self.doc.pages.iter().find(|p| &p.id == node_id) {
            return self.render_page_inner(page, opts);
        }

        let target = self.standalone_target(node_id)?;
        let root_occ = [(target.occ.occ_id.clone(), target.occ.source_id.clone())];
        self.render_surface(
            target.crop_bounds,
            opts.background,
            opts,
            Some(&root_occ),
            Some((target.root_world_ts, target.parent_origin)),
            || self.record_target(&target, opts),
        )
    }

    /// Records the commands that [`Self::render_node`] replays for a node other than a page.
    pub fn record_node(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
        self.record_target(&self.standalone_target(node_id)?, opts)
    }

    fn standalone_target(&self, node_id: &NodeId) -> DesignResult<StandaloneTarget<'_>> {
        resolve_standalone_target(self.doc, self.resolved, node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))
    }

    fn record_target(
        &self,
        target: &StandaloneTarget<'_>,
        opts: &RasterOptions,
    ) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
        let (_, _, base_w, base_h) = target.crop_bounds;
        let export_scale = opts
            .surface_size(base_w.max(1.0), base_h.max(1.0))
            .ok()
            .map(|(_, _, scale)| scale);
        let inputs = self.record_inputs_for(opts);
        display_list::record_node_display_list(inputs, target, opts.background, export_scale)
    }

    /// Renders an entire page cropped to its root children under `opts`.
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `page_id` is absent, or the same backend, limit, and
    /// render errors as [`Self::render_node`].
    pub fn render_page(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        ensure_backend_available(opts.backend)?;
        let page = self
            .doc
            .pages
            .iter()
            .find(|p| &p.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;
        self.render_page_inner(page, opts)
    }

    /// Renders each root child of `page_id` in order, invoking `on_artboard` per item so callers can drop outputs as they stream.
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `page_id` is missing, any render error from [`Self::render_node`], or the first error from `on_artboard`.
    pub fn render_artboards_streaming<F>(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
        mut on_artboard: F,
    ) -> DesignResult<()>
    where
        F: FnMut(ArtboardRender) -> DesignResult<()>,
    {
        ensure_backend_available(opts.backend)?;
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

    /// Renders all root children of `page_id` and collects them into a `Vec`.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::render_artboards_streaming`].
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
        let crop_bounds = compute_page_crop_bounds(self.doc, self.resolved, page);
        let ordered: Vec<(OccurrenceId, NodeId)> = page
            .root_children
            .iter()
            .filter_map(|child_id| {
                resolve_root_occurrence(self.doc, self.resolved, child_id)
                    .map(|occ| (occ.occ_id, occ.source_id))
            })
            .collect();

        let (crop_x, crop_y, crop_w, crop_h) = crop_bounds;
        let background = opts.background.or(page.background);
        self.render_surface(crop_bounds, background, opts, Some(&ordered), None, || {
            display_list::record_page_display_list(
                self.record_inputs_for(opts),
                &ordered,
                [crop_x, crop_y, crop_w, crop_h],
                background,
            )
        })
    }

    fn render_surface(
        &self,
        crop_bounds: (f32, f32, f32, f32),
        background: Option<ColorRgba>,
        opts: &RasterOptions,
        roots: Option<&[(OccurrenceId, NodeId)]>,
        root_seed: Option<(Transform2D, Option<(f32, f32)>)>,
        record: impl FnOnce() -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)>,
    ) -> DesignResult<RasterOutput> {
        #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
        if opts.backend != RenderBackend::Cpu {
            return self.render_surface_gpu(
                crop_bounds,
                background,
                opts,
                roots,
                root_seed,
                record,
            );
        }
        let backend_diag = GPU_UNAVAILABLE
            .filter(|_| opts.backend != RenderBackend::Cpu)
            .map(gpu_fallback_diag);
        self.render_surface_with_banded_supersample(
            crop_bounds,
            background,
            opts,
            roots,
            root_seed,
            ResolvedRenderBackend::Cpu,
            backend_diag,
            record,
        )
    }

    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    fn render_surface_gpu(
        &self,
        crop_bounds: (f32, f32, f32, f32),
        background: Option<ColorRgba>,
        opts: &RasterOptions,
        roots: Option<&[(OccurrenceId, NodeId)]>,
        root_seed: Option<(Transform2D, Option<(f32, f32)>)>,
        record: impl FnOnce() -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)>,
    ) -> DesignResult<RasterOutput> {
        let (_, _, base_w, base_h) = crop_bounds;
        let (width, height, scale) =
            surface::compute_surface_size(base_w.max(1.0), base_h.max(1.0), opts)?;
        // Refuses what cannot fit before anything is recorded.
        let pixels = PixelLimit::GPU.check([width, height])?;
        drop(opts.budget.try_reserve(pixels.saturating_mul(4))?);
        let (display_list, recorded) = record()?;
        // The list may be recorded relative to another origin than `crop_bounds`.
        let [crop_x, crop_y, ..] = display_list.crop_bounds;

        let target = gpu::replay::GpuReplayTarget {
            viewport_ts: Transform2D {
                m00: scale,
                m01: 0.0,
                m02: -crop_x * scale,
                m10: 0.0,
                m11: scale,
                m12: -crop_y * scale,
            },
            eff_scale: scale,
            target_size: [width, height],
            background,
            rounding: opts.rounding,
            look: opts.look,
        };
        let mut gpu_diagnostics = Vec::new();
        let rendered = gpu::render_display_list_blocking(
            &display_list,
            target,
            self.assets,
            &opts.budget,
            &mut gpu_diagnostics,
        );
        let (pixels, pixels_res) = match rendered {
            Ok(rendered) => rendered,
            Err(err) if opts.backend == RenderBackend::Auto => {
                ensure_cpu_can_replace_gpu([width, height], &err)?;
                return self.render_surface_with_banded_supersample(
                    crop_bounds,
                    background,
                    opts,
                    roots,
                    root_seed,
                    ResolvedRenderBackend::Cpu,
                    Some(gpu_fallback_diag(&err.to_string())),
                    || Ok((display_list, recorded)),
                );
            }
            Err(err) => return Err(err),
        };
        // Release the IR reservation before PNG encoding charges the same budget.
        drop(display_list);

        let mut diagnostics = recorded;
        crate::ir::extend_diagnostics_dedup(&mut diagnostics, gpu_diagnostics);
        let image = RgbaImage {
            width,
            height,
            pixels,
            budget_guard: ReservationHandle::from_reservation(pixels_res),
        };
        let (png_bytes, png_res) = encode_rgba_png_deterministic_budgeted(&image, &opts.budget)?;
        let png_sha256 = hex::encode(Sha256::digest(&png_bytes));
        Ok(RasterOutput {
            image,
            png_bytes,
            png_sha256,
            scale_applied: scale,
            diagnostics,
            backend_used: ResolvedRenderBackend::Gpu,
            budget_guard: ReservationHandle::from_reservation(png_res),
        })
    }
}

/// Compares `diag` with the whole list; many at once go through [`extend_diagnostics_dedup`].
pub(crate) fn push_diagnostic_dedup_into(
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    diag: CapabilityDiagnostic,
) {
    if !diagnostics.contains(&diag) {
        diagnostics.push(diag);
    }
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

pub(crate) fn first_solid_fill_color(node: &NodeRecord) -> Option<ColorRgba> {
    for fill in &node.fills {
        if !fill.visible {
            continue;
        }
        if let Some(color) = solid_color_with_opacity(fill) {
            return Some(color);
        }
    }
    None
}

fn solid_color_with_opacity(paint: &Paint) -> Option<ColorRgba> {
    let PaintKind::Solid { mut color, .. } = paint.kind else {
        return None;
    };
    color.a = (color.a * paint.opacity).clamp(0.0, 1.0);
    Some(color)
}

pub(crate) fn tint_svg_current_color(svg: &str, color: ColorRgba) -> String {
    let hex = color.to_hex_string();
    svg.replace("currentColor", &hex)
}

pub(crate) fn estimate_shaped_text_bytes(shaped: &ShapedText) -> usize {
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

/// Paint every raster and SVG text path applies to glyphs without their own span colour.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TextPaintPlan<'n> {
    /// No fill is visible, or a stored text states none; the node paint draws nothing.
    Hidden,
    /// Colour with the paint opacity already multiplied in.
    Solid(ColorRgba),
    /// Visible fills, bottom to top, that need the full paint pipeline.
    Layers(Vec<&'n Paint>),
}

/// Expects a node whose bindings and shared styles are already materialized.
pub(crate) fn plan_text_paint<'n>(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node: &'n NodeRecord,
) -> TextPaintPlan<'n> {
    let fills = match node_text_paint_source(node) {
        TextPaintSource::Fills(paints) | TextPaintSource::FillStyle { paints, .. } => paints,
        TextPaintSource::Color(color) | TextPaintSource::ColorWithToken { color, .. } => {
            return TextPaintPlan::Solid(color);
        }
        // An unresolved token paints black; `text_paint_diagnostics` reports it.
        TextPaintSource::FillToken(token) | TextPaintSource::ColorToken(token) => {
            let color = text_token_color(doc, resolved, token).unwrap_or_default();
            return TextPaintPlan::Solid(color);
        }
        TextPaintSource::NoFill => return TextPaintPlan::Hidden,
        TextPaintSource::StyleRef(_) | TextPaintSource::DefaultBlack => {
            return TextPaintPlan::Solid(ColorRgba::default());
        }
    };
    let visible: Vec<&Paint> = fills
        .iter()
        .filter(|paint| paint.visible && paint.opacity > 0.0)
        .collect();
    let plain_solid = match visible.as_slice() {
        [] => return TextPaintPlan::Hidden,
        [only] if matches!(only.blend_mode, BlendMode::Normal | BlendMode::PassThrough) => {
            solid_color_with_opacity(only)
        }
        _ => None,
    };
    plain_solid.map_or(TextPaintPlan::Layers(visible), TextPaintPlan::Solid)
}

/// Colour a style override paints itself with; `None` when it inherits the node paint.
pub(crate) fn own_text_style_color(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    text: &TextData,
    color: Option<ColorRgba>,
    color_token: Option<&str>,
) -> Option<ColorRgba> {
    let own = color.or_else(|| text_token_color(doc, resolved, color_token?))?;
    let matches_default = text_style_color(doc, resolved, &text.default_style).is_some_and(|def| {
        crate::ir::same_text_color_source(
            doc,
            (own, color_token),
            (def, text.default_style.color_token.as_deref()),
        )
    });
    (!matches_default).then_some(own)
}

/// Colour a span paints itself with; `None` when it inherits the node paint, which includes a
/// span whose paint source matches the node's default style.
pub(crate) fn run_own_color(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    text: &TextData,
    run_style: Option<&TextStyle>,
) -> Option<ColorRgba> {
    let run_style = run_style?;
    own_text_style_color(
        doc,
        resolved,
        text,
        run_style.color,
        run_style.color_token.as_deref(),
    )
}

/// Reports every text colour token that neither the bindings nor the token table resolved.
pub(crate) fn text_paint_diagnostics(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node: &NodeRecord,
) -> Vec<CapabilityDiagnostic> {
    let node_token = match node_text_paint_source(node) {
        TextPaintSource::FillToken(token) | TextPaintSource::ColorToken(token) => {
            Some((token, "black"))
        }
        _ => None,
    };
    let run_tokens = node
        .text
        .iter()
        .flat_map(|text| &text.runs)
        .filter(|run| run.style.color.is_none())
        .filter_map(|run| Some((run.style.color_token.as_deref()?, "the node paint")));
    node_token
        .into_iter()
        .chain(run_tokens)
        .filter(|(token, _)| text_token_color(doc, resolved, token).is_none())
        .map(|(token, substitute)| CapabilityDiagnostic {
            code: "UnresolvedTextColorToken".to_owned(),
            node_id: Some(node.id.as_str().to_owned()),
            message: format!(
                "text color token `{token}` did not resolve to a color; painted with {substitute}"
            ),
        })
        .collect()
}

fn text_style_color(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    style: &TextStyle,
) -> Option<ColorRgba> {
    style.color.or_else(|| {
        let token = style.color_token.as_deref()?;
        text_token_color(doc, resolved, token)
    })
}

fn text_token_color(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    token: &str,
) -> Option<ColorRgba> {
    let values = &resolved.tokens.values;
    let value = values.get(&normalize_token_key(token)).or_else(|| {
        let (collection, name) = resolve_alias_target(doc, "", token).ok()?;
        values.get(&format!("{collection}.{name}"))
    })?;
    match value {
        VariableValue::Color(color) => Some(*color),
        _ => None,
    }
}

pub(crate) fn run_style_for_cluster(text: &TextData, cluster: usize) -> Option<&TextStyle> {
    text.runs
        .iter()
        .rfind(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}

pub(crate) fn utf16_offset_to_utf8(s: &str, u16_offset: usize) -> usize {
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= u16_offset {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::NodeKind;

    #[test]
    fn raster_options_defaults_to_cpu_backend() {
        assert_eq!(RasterOptions::default().backend, RenderBackend::Cpu);
    }

    fn render_rect(backend: RenderBackend) -> DesignResult<RasterOutput> {
        let id = NodeId::new("rect");
        let mut doc = AkDesignDocument::default();
        doc.nodes.insert(
            id.clone(),
            NodeRecord {
                id: id.clone(),
                kind: NodeKind::Rectangle,
                name: "rect".to_owned(),
                width: 16.0,
                height: 8.0,
                ..NodeRecord::default()
            },
        );
        let resolved = ResolvedView::default();
        let assets = crate::assets::WorkspaceAssetStore::new();
        let shaper = crate::text_icons::CosmicTextShaper::new();
        let icons = crate::text_icons::LucideIconResolver::new();
        let opts = RasterOptions {
            backend,
            ..RasterOptions::default()
        };
        Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons).render_node(&id, &opts)
    }

    fn count(output: &RasterOutput, code: &str) -> usize {
        let found = output.diagnostics.iter().filter(|diag| diag.code == code);
        found.count()
    }

    #[test]
    fn cpu_backend_stays_on_cpu_without_a_fallback_diagnostic() {
        let output = render_rect(RenderBackend::Cpu).unwrap();
        assert_eq!(output.backend_used, ResolvedRenderBackend::Cpu);
        assert_eq!(count(&output, "GpuFallbackToCpu"), 0);
        assert_eq!(count(&output, "CpuRenderApproximation"), 0);
    }

    #[test]
    fn each_backend_has_its_own_most_pixels() {
        const {
            assert!(PixelLimit::CPU.max < PixelLimit::GPU.max);
        }
        let error = |limit: PixelLimit, size| limit.check(size).unwrap_err().to_string();
        assert_eq!(PixelLimit::CPU.check([8192, 4096]).unwrap(), 33_554_432);
        assert_eq!(PixelLimit::GPU.check([8192, 8192]).unwrap(), 67_108_864);
        assert!(error(PixelLimit::CPU, [8192, 4097]).contains("MAX_CPU_RENDER_PIXELS"));
        let too_large = error(PixelLimit::GPU, [8192, 8193]);
        assert!(too_large.contains("for MAX_RENDER_PIXELS: actual 67117056 > max 67108864"));
        assert!(error(PixelLimit::GPU, [16_385, 1]).contains("MAX_RENDER_EDGE"));
        assert!(error(PixelLimit::GPU, [u32::MAX; 2]).contains("MAX_RENDER_EDGE"));

        assert_eq!(pixel_limit(RenderBackend::Cpu), PixelLimit::CPU);
        let blocking_gpu = cfg!(all(feature = "gpu", not(target_arch = "wasm32")));
        let of_gpu = [PixelLimit::CPU, PixelLimit::GPU][usize::from(blocking_gpu)];
        for backend in [RenderBackend::Gpu, RenderBackend::Auto] {
            assert_eq!(pixel_limit(backend), of_gpu, "{backend}");
        }
    }

    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    #[test]
    fn a_failed_gpu_is_replaced_only_where_the_cpu_may_draw() {
        let failed = DesignError::Render("GPU device lost".to_owned());
        assert!(ensure_cpu_can_replace_gpu([8192, 4096], &failed).is_ok());
        let error = ensure_cpu_can_replace_gpu([8192, 4097], &failed).unwrap_err();
        let error = error.to_string();
        for part in [
            "8192x4097",
            "GPU device lost",
            "MAX_CPU_RENDER_PIXELS is 33554432",
            ", MAX_RENDER_PIXELS is 67108864",
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
    }

    #[test]
    fn auto_backend_reports_a_fallback_exactly_when_it_lands_on_cpu() {
        let output = render_rect(RenderBackend::Auto).unwrap();
        let expected = match output.backend_used {
            ResolvedRenderBackend::Gpu => 0,
            ResolvedRenderBackend::Cpu => 1,
        };
        assert_eq!(count(&output, "GpuFallbackToCpu"), expected);
        assert_eq!((output.image.width, output.image.height), (16, 8));
    }

    #[cfg(not(feature = "gpu"))]
    #[test]
    fn gpu_backend_requires_the_crate_feature() {
        let err = render_rect(RenderBackend::Gpu).unwrap_err();
        assert!(matches!(err, DesignError::UnsupportedFeature(_)));
    }
}
