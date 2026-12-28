//! Core extension traits decoupling engine stages from concrete implementations.
//!
//! Defines the thread-safe (`Send + Sync`) contracts for parsing ([`DesignParser`]),
//! formatting ([`DesignFormatter`]), asset lookup ([`AssetLookup`]), text shaping
//! ([`TextShaper`]), icon resolution ([`IconResolver`]), layout ([`LayoutEngine`]),
//! `.fig` compilation ([`FigCompiler`]), pixel comparison ([`PixelComparator`]), parity
//! execution ([`RenderAndCompare`], [`ParitySession`]), and read-only MCP service dispatch
//! ([`DesignService`]).

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AssetStore, AssetStream, BlurLook, CodeConnectEntry, CompiledFigArtifact,
    DiffOptions, FigmaRounding, FontFaceData, LayoutBox, McpToolResult, NodeId, OccurrenceId,
    ParityReport, ParityTarget, ParseMode, ParsedModule, PixelDiffReport, PreparedRenderData,
    RenderBackend, RenderSettings, ResolvedView, RgbaImage, ShapedText, TextData, TextMetrics,
    ThemeOverlay, VerifyDesignParams, ViewportSpec,
};

/// Parses `.akdesign` source text into a [`ParsedModule`].
pub trait DesignParser: Send + Sync {
    /// Parses `source` under `mode` with default limits.
    ///
    /// # Errors
    /// Returns [`DesignError::Parse`] on syntax errors or [`DesignError::LimitExceeded`] when input exceeds caps.
    fn parse(&self, source: &str, mode: ParseMode) -> DesignResult<ParsedModule>;

    /// Parses `source` under `mode` using `limits`; defaults to delegating to [`Self::parse`].
    ///
    /// # Errors
    /// Returns [`DesignError::Parse`] or [`DesignError::LimitExceeded`] on invalid or oversized input.
    fn parse_with_limits(
        &self,
        source: &str,
        mode: ParseMode,
        _limits: &crate::limits::DesignLimits,
    ) -> DesignResult<ParsedModule> {
        self.parse(source, mode)
    }
}

/// Formats IR documents and modules back into canonical `.akdesign` text.
pub trait DesignFormatter: Send + Sync {
    /// Formats a standalone [`AkDesignDocument`] as a single-file `.akdesign` source string.
    fn format(&self, doc: &AkDesignDocument) -> String;
    /// Formats a [`ParsedModule`], preserving its module kind, imports, slots, and preservation reference.
    ///
    /// # Errors
    /// Returns an error if module formatting cannot represent the module structure.
    fn format_module(&self, module: &ParsedModule) -> DesignResult<String>;
    /// Assigns deterministic `SourceId` values to pages and nodes missing valid authored IDs.
    fn assign_missing_ids(&self, doc: &mut AkDesignDocument);
}

/// Read-only lookup for binary image assets keyed by content hash.
pub trait AssetLookup: Send + Sync {
    /// Returns an in-memory byte slice for `hash` if resident.
    fn get_asset(&self, hash: &str) -> Option<&[u8]>;
    /// Streams an asset's bytes; `Ok(None)` when the asset is unknown.
    fn open_asset(&self, hash: &str) -> DesignResult<Option<AssetStream<'_>>> {
        Ok(self.get_asset(hash).map(AssetStream::from_slice))
    }
    /// The hash of the reduced image that the file stores for the image `sha256`.
    fn thumbnail_of(&self, _sha256: &str) -> Option<&str> {
        None
    }
}

/// Measures and shapes text runs into positioned glyphs and resolves font bytes.
pub trait TextShaper: Send + Sync {
    /// Measures laid-out text bounds within optional `max_width` and `max_height` constraints in px.
    ///
    /// # Errors
    /// Returns an error if text shaping fails.
    fn measure_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<TextMetrics>;
    /// Produces concrete font-face identity and positioned glyphs so `raster` and `kiwi` never reshape text.
    fn shape_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<ShapedText>;
    /// Resolves exact font bytes and collection face index for a `ShapedGlyphRun::face_id` (including fallbacks).
    fn font_face(&self, face_id: &str) -> Option<FontFaceData>;
    /// Lists font family names currently loaded in the shaper.
    fn available_fonts(&self) -> Vec<String>;
}

/// Resolves built-in icon names to static SVG markup.
pub trait IconResolver: Send + Sync {
    /// Returns the SVG string for `name`, or `None` if unknown.
    fn resolve_svg(&self, name: &str) -> Option<&'static str>;
    /// Returns all registered icon names.
    fn list_icons(&self) -> Vec<&'static str>;
}

/// Computes world-space [`LayoutBox`] geometry for every expanded occurrence on a page.
pub trait LayoutEngine: Send + Sync {
    /// Lays out `page_id` in `doc` using resolved tokens/instances and `shaper`.
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `page_id` is missing or [`DesignError::Layout`] on layout failure.
    fn compute_layout(
        &self,
        doc: &AkDesignDocument,
        page_id: &NodeId,
        resolved: &ResolvedView,
        shaper: &dyn TextShaper,
    ) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>>;
}

/// Compiles IR documents to binary `.fig` containers and imports `.fig` containers back to IR.
pub trait FigCompiler: Send + Sync {
    /// Consumes pre-shaped `PreparedRenderData` when supplied so Kiwi encoding reuses positioned glyphs verbatim.
    fn compile_fig(
        &self,
        doc: &AkDesignDocument,
        assets: &AssetStore,
        prepared: Option<&PreparedRenderData>,
    ) -> DesignResult<Vec<u8>>;
    /// Imports raw `.fig` bytes into an [`AkDesignDocument`] and its embedded [`AssetStore`].
    ///
    /// # Errors
    /// Returns [`DesignError::Codec`] or [`DesignError::LimitExceeded`] on invalid or oversized `.fig` input.
    fn import_fig(&self, fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)>;
}

/// Computes per-pixel YIQ/AA diff metrics and SSIM between two RGBA images.
pub trait PixelComparator: Send + Sync {
    /// Compares equal-sized RGBA buffers `a` and `b` under `opts`.
    ///
    /// # Errors
    /// Returns [`DesignError::InvalidParams`] on mismatched/zero dimensions or invalid threshold, or [`DesignError::LimitExceeded`].
    fn diff_rgba(
        &self,
        a: &RgbaImage,
        b: &RgbaImage,
        opts: DiffOptions,
    ) -> DesignResult<PixelDiffReport>;
}

/// Renders a [`ParityTarget`] and compares it against its reference PNG.
pub trait RenderAndCompare: Send + Sync {
    /// Renders and compares `target` using default [`RenderSettings`].
    ///
    /// # Errors
    /// Returns an error if loading, rendering, reference decoding, or pixel diffing fails.
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport>;

    /// Renders and compares `target` with explicit [`RenderSettings`].
    ///
    /// The default implementation rejects [`RenderBackend::Gpu`], [`FigmaRounding::Plugin`],
    /// and non-default [`BlurLook`] with [`DesignError::UnsupportedFeature`].
    ///
    /// # Errors
    /// Returns [`DesignError::UnsupportedFeature`] for unsupported settings, or any render/comparison error.
    fn render_and_compare_with(
        &self,
        target: &ParityTarget,
        settings: RenderSettings,
    ) -> DesignResult<ParityReport> {
        if settings.backend == RenderBackend::Gpu {
            return Err(DesignError::UnsupportedFeature(
                "GPU render backend is not supported by this RenderAndCompare implementation"
                    .to_owned(),
            ));
        }
        if settings.rounding == FigmaRounding::Plugin {
            return Err(DesignError::UnsupportedFeature(
                "plugin rounding is not supported by this RenderAndCompare implementation"
                    .to_owned(),
            ));
        }
        if settings.look.changed().is_some() {
            return Err(DesignError::UnsupportedFeature(
                "a blur kernel or dither other than Figma's is not supported by this RenderAndCompare implementation"
                    .to_owned(),
            ));
        }
        self.render_and_compare(target)
    }

    /// Loads the source shared by `targets` once; `None` means that this renderer has no sessions.
    fn open_parity_session(
        &self,
        _targets: &[&ParityTarget],
    ) -> DesignResult<Option<Box<dyn ParitySession + '_>>> {
        Ok(None)
    }
}

/// A loaded source that is compared for many targets; each comparison re-checks the source files.
pub trait ParitySession: Send + Sync {
    /// Renders and compares `target` under `settings` using the session's preloaded source.
    ///
    /// # Errors
    /// Returns [`DesignError::Merge`] if a source file changed since session open, or any render/diff error.
    fn render_and_compare(
        &self,
        target: &ParityTarget,
        settings: RenderSettings,
    ) -> DesignResult<ParityReport>;
}

/// Read-only backend contract backing the MCP tool server in [`crate::mcp`].
pub trait DesignService: Send + Sync {
    /// Compiles `file` to a cached `.fig` artifact with optional `overlay` and `viewport`.
    fn compile_to_fig(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact>;
    /// Emits sparse XML tree metadata for `file`, optionally rooted at `node_id` and capped at `max_depth`.
    fn get_metadata(
        &self,
        file: &str,
        node_id: Option<&str>,
        max_depth: Option<u32>,
    ) -> DesignResult<McpToolResult>;
    /// Emits framework codegen, layout boxes, resolved tokens, and Code Connect hints for `node_id`.
    #[allow(clippy::too_many_arguments)]
    fn get_design_context(
        &self,
        file: &str,
        node_id: &str,
        client_frameworks: Option<&str>,
        client_languages: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<McpToolResult>;
    /// Exports variable definitions and shared styles for `file` in the requested `format`.
    fn get_variable_defs(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        format: Option<&str>,
    ) -> DesignResult<McpToolResult>;
    /// Renders a PNG screenshot of `file` (or `node_id`) for MCP consumers.
    #[allow(clippy::too_many_arguments)]
    fn get_screenshot(
        &self,
        file: &str,
        node_id: Option<&str>,
        scale: Option<f32>,
        max_edge: Option<u32>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        look: BlurLook,
    ) -> DesignResult<McpToolResult>;
    /// Returns Code Connect mappings for `file`, optionally filtered to `node_ids`.
    fn get_code_connect_map(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<BTreeMap<String, CodeConnectEntry>>;
    /// Returns Code Connect mappings alongside an optional effective MCP response byte cap.
    fn get_code_connect_map_with_limit(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<(BTreeMap<String, CodeConnectEntry>, Option<usize>)> {
        self.get_code_connect_map(file, node_ids)
            .map(|map| (map, None))
    }
    /// Returns the active MCP response byte ceiling if overridden by workspace limits.
    fn effective_mcp_response_limit_bytes(&self) -> Option<usize> {
        None
    }
    /// Runs a verification mode (`lint`, `overlaps`, `diff_design`, `diff_pixels`, or matrix sweeps) on `file`.
    fn verify_design(&self, file: &str, params: &VerifyDesignParams)
    -> DesignResult<McpToolResult>;
}
