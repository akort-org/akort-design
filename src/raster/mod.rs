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
pub(crate) mod frame;
#[cfg(feature = "gpu")]
pub mod gpu;
pub(crate) mod hit;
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
pub(crate) use frame::pixel_limit;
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
    MAX_DECODED_IMAGE_BUFFER_BYTES, MAX_SURFACE_BYTES, PngCompression,
    encode_rgba_png_deterministic, encode_rgba_png_deterministic_budgeted,
    encode_rgba_png_reported,
};
pub(crate) use surface::{PixelLimit, alloc_budgeted_mask, alloc_budgeted_pixmap};
pub use svg_export::{SvgExportOutput, export_svg, export_svg_with_assets, export_svg_with_budget};
pub(crate) use transforms::{
    build_node_local_transform, compute_page_crop_bounds, covers_masked_siblings,
    resolve_occurrence_box, resolve_standalone_target, transform2d_to_affine, transform2d_to_skia,
};

use tiny_skia::FillRule;

use crate::ir::{
    AkDesignDocument, BlendMode, CapabilityDiagnostic, ColorRgba, NodeId, NodeRecord, Paint,
    PaintKind, PositionedGlyph, PreparedRenderData, ResolvedView, RgbaImage, ShapedGlyphRun,
    ShapedText, TextData, TextPaintSource, TextStyle, Transform2D, VariableValue,
    node_text_paint_source,
};
use crate::limits::{DesignLimits, ReservationHandle};
use crate::traits::{AssetLookup, IconResolver, TextShaper};
use crate::variables::resolve::{normalize_token_key, resolve_alias_target};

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
        let inputs = self.record_inputs(opts.budget.clone());
        display_list::RecordInputs {
            emoji: opts.emoji.clone(),
            font_dirs: if opts.font_dirs.is_empty() {
                inputs.font_dirs
            } else {
                &opts.font_dirs
            },
            ..inputs
        }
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

    #[test]
    fn raster_options_defaults_to_cpu_backend() {
        assert_eq!(RasterOptions::default().backend, RenderBackend::Cpu);
    }
}
