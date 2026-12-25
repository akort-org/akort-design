use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AssetStore, AssetStream, BlurLook, CodeConnectEntry, CompiledFigArtifact,
    DiffOptions, FigmaRounding, FontFaceData, LayoutBox, McpToolResult, NodeId, OccurrenceId,
    ParityReport, ParityTarget, ParseMode, ParsedModule, PixelDiffReport, PreparedRenderData,
    RenderBackend, RenderSettings, ResolvedView, RgbaImage, ShapedText, TextData, TextMetrics,
    ThemeOverlay, VerifyDesignParams, ViewportSpec,
};

pub trait DesignParser: Send + Sync {
    fn parse(&self, source: &str, mode: ParseMode) -> DesignResult<ParsedModule>;

    fn parse_with_limits(
        &self,
        source: &str,
        mode: ParseMode,
        _limits: &crate::limits::DesignLimits,
    ) -> DesignResult<ParsedModule> {
        self.parse(source, mode)
    }
}

pub trait DesignFormatter: Send + Sync {
    fn format(&self, doc: &AkDesignDocument) -> String;
    fn format_module(&self, module: &ParsedModule) -> DesignResult<String>;
    fn assign_missing_ids(&self, doc: &mut AkDesignDocument);
}

pub trait AssetLookup: Send + Sync {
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

pub trait TextShaper: Send + Sync {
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
    fn available_fonts(&self) -> Vec<String>;
}

pub trait IconResolver: Send + Sync {
    fn resolve_svg(&self, name: &str) -> Option<&'static str>;
    fn list_icons(&self) -> Vec<&'static str>;
}

pub trait LayoutEngine: Send + Sync {
    fn compute_layout(
        &self,
        doc: &AkDesignDocument,
        page_id: &NodeId,
        resolved: &ResolvedView,
        shaper: &dyn TextShaper,
    ) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>>;
}

pub trait FigCompiler: Send + Sync {
    /// Consumes pre-shaped `PreparedRenderData` when supplied so Kiwi encoding reuses positioned glyphs verbatim.
    fn compile_fig(
        &self,
        doc: &AkDesignDocument,
        assets: &AssetStore,
        prepared: Option<&PreparedRenderData>,
    ) -> DesignResult<Vec<u8>>;
    fn import_fig(&self, fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)>;
}

pub trait PixelComparator: Send + Sync {
    fn diff_rgba(
        &self,
        a: &RgbaImage,
        b: &RgbaImage,
        opts: DiffOptions,
    ) -> DesignResult<PixelDiffReport>;
}

pub trait RenderAndCompare: Send + Sync {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport>;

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
    fn render_and_compare(
        &self,
        target: &ParityTarget,
        settings: RenderSettings,
    ) -> DesignResult<ParityReport>;
}

pub trait DesignService: Send + Sync {
    fn compile_to_fig(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact>;
    fn get_metadata(
        &self,
        file: &str,
        node_id: Option<&str>,
        max_depth: Option<u32>,
    ) -> DesignResult<McpToolResult>;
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
    fn get_variable_defs(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        format: Option<&str>,
    ) -> DesignResult<McpToolResult>;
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
    fn get_code_connect_map(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<BTreeMap<String, CodeConnectEntry>>;
    fn get_code_connect_map_with_limit(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<(BTreeMap<String, CodeConnectEntry>, Option<usize>)> {
        self.get_code_connect_map(file, node_ids)
            .map(|map| (map, None))
    }
    fn effective_mcp_response_limit_bytes(&self) -> Option<usize> {
        None
    }
    fn verify_design(&self, file: &str, params: &VerifyDesignParams)
    -> DesignResult<McpToolResult>;
}
