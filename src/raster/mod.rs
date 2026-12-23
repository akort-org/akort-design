pub(crate) mod corner_radii;
pub(crate) mod cpu;
pub mod display_list;
pub mod exact;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod paint;
pub mod pixel_diff;
pub mod svg_export;

mod effects;
mod geometry;
pub(crate) mod halo;
mod masks;
mod supersample;
mod surface;
mod transforms;

pub use crate::ir::{FigmaRounding, RenderBackend, ResolvedRenderBackend, gpu_fallback_diag};
pub use crate::limits::{MemoryReservation, RequestMemoryBudget};
pub(crate) use geometry::{
    build_node_path, build_rounded_rect_path, build_vector_path, path_to_svg_d,
};
pub(crate) use masks::{is_active_sibling_mask, rasterize_boolean_mask_coverage};
pub use pixel_diff::{
    DefaultPixelComparator, DiffBounds, diff_rgba_with_bounds, diff_rgba_with_bounds_precharged,
    diff_rgba_with_budget,
};
pub use surface::{
    MAX_DECODED_IMAGE_BUFFER_BYTES, MAX_SURFACE_BYTES, encode_rgba_png_deterministic,
    encode_rgba_png_deterministic_budgeted,
};
pub(crate) use surface::{alloc_budgeted_mask, alloc_budgeted_pixmap};
pub use svg_export::{SvgExportOutput, export_svg, export_svg_with_assets, export_svg_with_budget};
use transforms::StandaloneTarget;
pub(crate) use transforms::{
    build_node_local_transform, compute_page_crop_bounds, resolve_occurrence_box,
    resolve_standalone_target, transform2d_to_skia,
};

#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
use sha2::{Digest, Sha256};
use tiny_skia::FillRule;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, CapabilityDiagnostic, ColorRgba, NodeId, NodeRecord, OccurrenceId,
    PageMeta, Paint, PaintKind, PositionedGlyph, PreparedRenderData, ResolvedView, RgbaImage,
    ShapedGlyphRun, ShapedText, TextData, TextPaintSource, TextStyle, Transform2D, VariableValue,
    is_unfilled_stored_text, node_text_paint_source,
};
use crate::layout::resolve_root_occurrence;
use crate::limits::{DesignLimits, ReservationHandle};
use crate::traits::{AssetLookup, IconResolver, TextShaper};
use crate::variables::resolve::{normalize_token_key, resolve_alias_target};

use display_list::DisplayList;

#[derive(Debug, Clone)]
pub struct RasterOptions {
    pub scale: f32,
    pub max_edge: Option<u32>,
    pub background: Option<ColorRgba>,
    pub budget: RequestMemoryBudget,
    pub backend: RenderBackend,
    pub rounding: FigmaRounding,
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
    pub backend_used: ResolvedRenderBackend,
    pub budget_guard: ReservationHandle,
}

const GPU_UNAVAILABLE: Option<&str> = if cfg!(not(feature = "gpu")) {
    Some("GPU backend requires the `gpu` crate feature")
} else if cfg!(target_arch = "wasm32") {
    Some("blocking GPU rendering is unavailable on wasm32; use `WasmGpuRenderer`")
} else {
    None
};

fn ensure_backend_available(backend: RenderBackend) -> DesignResult<()> {
    match GPU_UNAVAILABLE {
        Some(reason) if backend == RenderBackend::Gpu => {
            Err(DesignError::UnsupportedFeature(reason.to_owned()))
        }
        _ => Ok(()),
    }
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
    limits: DesignLimits,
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
            limits: DesignLimits::default(),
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
            limits: DesignLimits::default(),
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

    pub fn with_limits(mut self, limits: DesignLimits) -> Self {
        self.limits = limits;
        self
    }

    pub(crate) fn record_inputs(
        &self,
        budget: RequestMemoryBudget,
    ) -> display_list::RecordInputs<'_> {
        display_list::RecordInputs {
            doc: self.doc,
            resolved: self.resolved,
            shaper: self.shaper,
            icons: self.icons,
            prepared: self.prepared,
            cosmic_shaper: self.cosmic_shaper,
            limits: self.limits,
            budget,
        }
    }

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
        let (crop_x, crop_y, crop_w, crop_h) = target.crop_bounds;
        display_list::record_node_display_list(
            self.record_inputs(opts.budget.clone()),
            &target.occ.occ_id,
            &target.occ.source_id,
            target.root_world_ts,
            target.parent_origin,
            [crop_x, crop_y, crop_w, crop_h],
            opts.background,
        )
    }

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
        self.render_surface(crop_bounds, background, opts, Some(&ordered), || {
            display_list::record_page_display_list(
                self.record_inputs(opts.budget.clone()),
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
        record: impl FnOnce() -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)>,
    ) -> DesignResult<RasterOutput> {
        #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
        if opts.backend != RenderBackend::Cpu {
            return self.render_surface_gpu(crop_bounds, background, opts, roots, record);
        }
        let backend_diag = GPU_UNAVAILABLE
            .filter(|_| opts.backend != RenderBackend::Cpu)
            .map(gpu_fallback_diag);
        self.render_surface_with_banded_supersample(
            crop_bounds,
            background,
            opts,
            roots,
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
        record: impl FnOnce() -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)>,
    ) -> DesignResult<RasterOutput> {
        let (_, _, base_w, base_h) = crop_bounds;
        let (width, height, scale) =
            surface::compute_surface_size(base_w.max(1.0), base_h.max(1.0), opts)?;
        // Enforces the CPU surface limits before recording; the lazily zeroed pixels are never touched.
        drop(alloc_budgeted_pixmap(&opts.budget, width, height)?);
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
                return self.render_surface_with_banded_supersample(
                    crop_bounds,
                    background,
                    opts,
                    roots,
                    ResolvedRenderBackend::Cpu,
                    Some(gpu_fallback_diag(&err.to_string())),
                    || Ok((display_list, recorded)),
                );
            }
            Err(err) => return Err(err),
        };
        // Release the IR reservation before PNG encoding charges the same budget.
        drop(display_list);

        let mut diagnostics = Vec::with_capacity(recorded.len());
        for diag in recorded.into_iter().chain(gpu_diagnostics) {
            push_diagnostic_dedup_into(&mut diagnostics, diag);
        }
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

pub(crate) fn push_diagnostic_dedup_into(
    diagnostics: &mut Vec<CapabilityDiagnostic>,
    diag: CapabilityDiagnostic,
) {
    if !diagnostics.iter().any(|existing| {
        existing.code == diag.code
            && existing.node_id == diag.node_id
            && existing.message == diag.message
    }) {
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
        TextPaintSource::DefaultBlack if is_unfilled_stored_text(doc, node) => {
            return TextPaintPlan::Hidden;
        }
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

/// Colour a span paints itself with; `None` when it inherits the node paint, which includes a
/// span whose paint source matches the node's default style.
pub(crate) fn run_own_color(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    text: &TextData,
    run_style: Option<&TextStyle>,
) -> Option<ColorRgba> {
    let run_style = run_style?;
    let own = text_style_color(doc, resolved, run_style)?;
    let matches_default = text_style_color(doc, resolved, &text.default_style).is_some_and(|def| {
        crate::ir::same_text_color_source(
            doc,
            (own, run_style.color_token.as_deref()),
            (def, text.default_style.color_token.as_deref()),
        )
    });
    (!matches_default).then_some(own)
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

    fn fallback_count(output: &RasterOutput) -> usize {
        output
            .diagnostics
            .iter()
            .filter(|diag| diag.code == "GpuFallbackToCpu")
            .count()
    }

    #[test]
    fn cpu_backend_stays_on_cpu_without_a_fallback_diagnostic() {
        let output = render_rect(RenderBackend::Cpu).unwrap();
        assert_eq!(output.backend_used, ResolvedRenderBackend::Cpu);
        assert_eq!(fallback_count(&output), 0);
    }

    #[test]
    fn auto_backend_reports_a_fallback_exactly_when_it_lands_on_cpu() {
        let output = render_rect(RenderBackend::Auto).unwrap();
        let expected = match output.backend_used {
            ResolvedRenderBackend::Gpu => 0,
            ResolvedRenderBackend::Cpu => 1,
        };
        assert_eq!(fallback_count(&output), expected);
        assert_eq!((output.image.width, output.image.height), (16, 8));
    }

    #[cfg(not(feature = "gpu"))]
    #[test]
    fn gpu_backend_requires_the_crate_feature() {
        let err = render_rect(RenderBackend::Gpu).unwrap_err();
        assert!(matches!(err, DesignError::UnsupportedFeature(_)));
    }
}
