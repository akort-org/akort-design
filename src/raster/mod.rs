pub(crate) mod cpu;
pub mod display_list;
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

pub use crate::ir::{RenderBackend, ResolvedRenderBackend, gpu_fallback_diag};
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
pub(crate) use transforms::{
    build_node_local_transform, compute_page_crop_bounds, resolve_occurrence_box,
    resolve_standalone_target, transform2d_to_skia,
};

use tiny_skia::FillRule;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, NodeId, NodeRecord, OccurrenceId, PageMeta,
    PaintKind, PositionedGlyph, PreparedRenderData, ResolvedView, RgbaImage, ShapedGlyphRun,
    ShapedText, TextData, TextStyle, Transform2D,
};
use crate::layout::resolve_root_occurrence;
use crate::limits::DesignLimits;
use crate::traits::{AssetLookup, IconResolver, TextShaper};

#[derive(Debug, Clone)]
pub struct RasterOptions {
    pub scale: f32,
    pub max_edge: Option<u32>,
    pub background: Option<ColorRgba>,
    pub budget: RequestMemoryBudget,
    pub backend: RenderBackend,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            scale: 1.0,
            max_edge: None,
            background: None,
            budget: RequestMemoryBudget::default(),
            backend: RenderBackend::Cpu,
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
    pub budget_guard: crate::limits::ReservationHandle,
}

fn resolve_render_backend(
    backend: RenderBackend,
) -> DesignResult<(ResolvedRenderBackend, Option<CapabilityDiagnostic>)> {
    match backend {
        RenderBackend::Cpu => Ok((ResolvedRenderBackend::Cpu, None)),
        RenderBackend::Auto => Ok((
            ResolvedRenderBackend::Cpu,
            Some(gpu_fallback_diag("GPU backend not yet enabled")),
        )),
        RenderBackend::Gpu => Err(DesignError::UnsupportedFeature(
            "GPU render backend is not yet enabled".to_owned(),
        )),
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
        let (backend_used, backend_diag) = resolve_render_backend(opts.backend)?;
        if let Some(page) = self.doc.pages.iter().find(|p| &p.id == node_id) {
            return self.render_page_inner(page, opts);
        }

        let target = resolve_standalone_target(self.doc, self.resolved, node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
        let root_occ = [(target.occ.occ_id.clone(), target.occ.source_id.clone())];
        let (crop_x, crop_y, crop_w, crop_h) = target.crop_bounds;
        self.render_surface_with_banded_supersample(
            target.crop_bounds,
            opts.background,
            opts,
            Some(&root_occ),
            backend_used,
            backend_diag,
            || {
                display_list::record_node_display_list(
                    self.record_inputs(opts.budget.clone()),
                    &target.occ.occ_id,
                    &target.occ.source_id,
                    target.root_world_ts,
                    target.parent_origin,
                    [crop_x, crop_y, crop_w, crop_h],
                    opts.background,
                )
            },
        )
    }

    pub fn render_page(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        let _ = resolve_render_backend(opts.backend)?;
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
        let _ = resolve_render_backend(opts.backend)?;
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
        let (backend_used, backend_diag) = resolve_render_backend(opts.backend)?;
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
        self.render_surface_with_banded_supersample(
            crop_bounds,
            background,
            opts,
            Some(&ordered),
            backend_used,
            backend_diag,
            || {
                display_list::record_page_display_list(
                    self.record_inputs(opts.budget.clone()),
                    &ordered,
                    [crop_x, crop_y, crop_w, crop_h],
                    background,
                )
            },
        )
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
        if let PaintKind::Solid { color, .. } = fill.kind {
            let mut c = color;
            c.a = (c.a * fill.opacity).clamp(0.0, 1.0);
            return Some(c);
        }
    }
    None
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

pub(crate) fn resolve_default_text_color(node: &NodeRecord, text: &TextData) -> ColorRgba {
    text.default_style
        .color
        .or_else(|| first_solid_fill_color(node))
        .unwrap_or_default()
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

    #[test]
    fn raster_options_defaults_to_cpu_backend() {
        assert_eq!(RasterOptions::default().backend, RenderBackend::Cpu);
    }

    #[test]
    fn resolve_render_backend_handles_all_variants() {
        let (cpu_backend, cpu_diag) = resolve_render_backend(RenderBackend::Cpu).unwrap();
        assert_eq!(cpu_backend, ResolvedRenderBackend::Cpu);
        assert!(cpu_diag.is_none());

        let (auto_backend, auto_diag) = resolve_render_backend(RenderBackend::Auto).unwrap();
        assert_eq!(auto_backend, ResolvedRenderBackend::Cpu);
        let diag = auto_diag.expect("auto backend should emit fallback diagnostic");
        assert_eq!(diag.code, "GpuFallbackToCpu");
        assert!(diag.node_id.is_none());

        let gpu_err = resolve_render_backend(RenderBackend::Gpu).unwrap_err();
        assert!(matches!(gpu_err, DesignError::UnsupportedFeature(_)));
    }
}
