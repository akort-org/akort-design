//! Workspace-jailed design engine coordinating compile, render, lint, diff, watch, and commit pipelines.
//!
//! [`DesignEngine`] is the primary entry point for operating on a workspace directory of
//! `.akdesign` modules and `.fig` files through [`crate::fs::JailedFs`] and [`TxManager`].
//! It exposes build/cache compilation ([`DesignEngine::compile_to_fig`]), raster/SVG rendering
//! ([`DesignEngine::render`], [`DesignEngine::render_direct`], [`RenderSession`],
//! [`DesignEngine::export_svg`]), authoring workflows (`import`, `split_import`, `sync_back`,
//! `extract`, `check`, `fmt`, `lint`, `lint_fix`, `tokens`, `sweep_matrix`), semantic/visual
//! diffs (`diff`, `diff_png_files`), and file watching ([`WorkspaceWatcher`]). All operations
//! enforce [`DesignEngineConfig`], workspace manifest limits, and [`RequestMemoryBudget`],
//! failing with [`DesignError::PathOutsideRoot`], [`DesignError::LimitExceeded`],
//! [`DesignError::Merge`] on concurrent workspace edits, or stage-specific errors.

pub mod cache;
pub mod commit;
pub mod watch;

mod author;
mod compile;
mod filter;
mod load;
mod mcp_service;
mod render;
pub mod render_pool;
pub mod render_session;
mod resolve;

pub use crate::assets::png_budget::decode_png_rgba_budgeted;
pub use cache::{
    COMPILER_VERSION, DESIGN_CACHE_DIR, InvalidationReport, SCHEMA_VERSION,
    build_prepared_render_data, cache_rel_path, compute_invalidation_closure,
    compute_project_cache_key, lookup_cached_fig, store_cached_fig,
};
pub use commit::{
    AKORT_DIR, CONFLICTS_DIR, CommitFailpoint, CommitHooks, CommitReport, LOCK_FILE_REL,
    RecoveryReport, TX_ACTIVE_DIR, TX_RETIRED_DIR, TX_STAGING_DIR, TxManager, TxManifest,
    TxManifestOp, TxOpKind,
};
pub use render_session::RenderSession;
pub use watch::{
    WatchChanges, WatchConfig, WatchTickResult, WorkspaceWatcher, scan_workspace_with_limits,
};

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Cursor, Read as _};
#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::path::Path;

use image::{ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};

use crate::assets::AssetValidationResult;
use crate::error::{DesignError, DesignResult};
use crate::fs::{FileDigest, JailedFs, WorkspaceFs as _};
use crate::fs_section::design_from_io;
use crate::ir::{
    AkDesignDocument, AssetSourceHandle, AssetStore, BlurLook, CapabilityDiagnostic, ColorRgba,
    CompiledFigArtifact, DiffOptions, DiffReport, FigmaRounding, ParseMode, PixelDiffReport,
    RenderBackend, ResolvedRenderBackend, ResolvedView, RgbaImage, ThemeOverlay, ViewportSpec,
};
use crate::lang::parse_source_with_limits;
use crate::limits::{
    DEFAULT_MAX_MATRIX, DesignLimits, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE,
    MAX_IMAGE_ENCODED_BYTES, MAX_PEAK_REQUEST_BYTES, MemoryReservation, RequestMemoryBudget,
    ReservationHandle,
};
use crate::linker::sha256_hex;
use crate::lint::{LintConfig, LintReport, OverlapAnalysis};
use crate::raster::{
    PixelLimit, RasterOptions, RasterOutput, compute_page_crop_bounds,
    diff_rgba_with_bounds_precharged, pixel_limit, resolve_standalone_target,
};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::variables::merge_theme_overlays_for_doc;

pub(crate) use filter::resolve_target_node_id;
pub(crate) use resolve::resolve_document_view;
use resolve::resolve_scoped_view;

const DIGEST_IGNORE_DIRS: &[&str] = &[".akort", ".git", "target", "node_modules"];
const SSIM_CHECK_DISABLED: f64 = -1.0;

/// Runtime configuration for [`DesignEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignEngineConfig {
    /// Resource limits enforced on workspace I/O, parsing, Kiwi, layout, and rendering; clamped to hard ceilings except `max_peak_request_bytes`, which fails [`DesignEngine::with_config`] if above [`MAX_PEAK_REQUEST_BYTES`].
    pub limits: DesignLimits,
    /// Default maximum cells allowed by [`DesignEngine::sweep_matrix`] (defaults to [`DEFAULT_MAX_MATRIX`] = 16; when left at default, defers to effective `limits.default_max_matrix`).
    pub max_matrix: usize,
    /// Whether `akdesign.toml` `[limits]` may raise limits up to hard ceilings when caller limits are at or above defaults (default `true`).
    pub allow_manifest_limits: bool,
}

impl Default for DesignEngineConfig {
    fn default() -> Self {
        Self {
            limits: DesignLimits::default(),
            max_matrix: DEFAULT_MAX_MATRIX,
            allow_manifest_limits: true,
        }
    }
}

/// Combined asset/document validation and lint report returned by [`DesignEngine::check`] and [`DesignEngine::check_strict`].
#[derive(Debug, Clone, PartialEq)]
pub struct CheckReport {
    /// Document and workspace asset validation findings.
    pub validation: AssetValidationResult,
    /// Static lint issues and overlap analysis.
    pub lint: LintReport,
    /// `true` iff `validation` has no errors and `lint.error_count == 0`.
    pub passed: bool,
}

/// Result of [`DesignEngine::fmt`], containing canonicalized file contents and an optional commit receipt.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormatReport {
    /// Map of workspace-relative `.akdesign` paths to their formatted source text.
    pub formatted_files: BTreeMap<String, String>,
    /// Atomic transaction receipt when `write` was `true`; `None` for dry-run formatting.
    pub commit: Option<CommitReport>,
}

/// Parameters controlling [`DesignEngine::render`], [`DesignEngine::render_direct`], and [`DesignEngine::open_render_session`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderRequest {
    /// Optional theme mode/token override applied before layout and rendering.
    pub overlay: Option<ThemeOverlay>,
    /// Optional responsive viewport override applied during layout.
    pub viewport: Option<ViewportSpec>,
    /// Positive finite pixel scale multiplier (default `1.0`).
    pub scale: f32,
    /// Optional positive maximum output width/height in pixels; downscales proportionally if exceeded.
    pub max_edge: Option<u32>,
    /// Optional canvas background override; pages default to `PageMeta::background`.
    pub background: Option<ColorRgba>,
    /// Render backend preference: [`RenderBackend::Cpu`] (default), [`RenderBackend::Auto`], or [`RenderBackend::Gpu`].
    #[serde(default)]
    pub backend: RenderBackend,
    /// Surface dimension rounding mode ([`FigmaRounding::Export`] by default).
    #[serde(default)]
    pub rounding: FigmaRounding,
    /// Blur kernel and dithering mode ([`BlurLook::DEFAULT`] by default).
    #[serde(default)]
    pub look: BlurLook,
}

impl RenderRequest {
    /// The export scale, or `None` when `max_edge` may shrink it.
    pub(crate) fn known_scale(&self) -> Option<f32> {
        self.max_edge.is_none().then_some(self.scale)
    }
}

impl Default for RenderRequest {
    fn default() -> Self {
        Self {
            overlay: None,
            viewport: None,
            scale: 1.0,
            max_edge: None,
            background: None,
            backend: RenderBackend::Cpu,
            rounding: FigmaRounding::DEFAULT,
            look: BlurLook::DEFAULT,
        }
    }
}

/// Rendered output paired with the [`CompiledFigArtifact`] metadata (empty path/hash for direct `.akdesign` renders).
#[derive(Debug, Clone, PartialEq)]
pub struct RenderResult {
    /// Compiled or source `.fig` artifact metadata associated with this render.
    pub artifact: CompiledFigArtifact,
    /// Rasterized RGBA image, deterministic PNG bytes, backend used, and diagnostics.
    pub output: RasterOutput,
}

impl RenderResult {
    /// Returns the concrete backend ([`ResolvedRenderBackend::Cpu`] or [`ResolvedRenderBackend::Gpu`]) that drew `output`.
    pub fn backend_used(&self) -> ResolvedRenderBackend {
        self.output.backend_used
    }
}

/// Semantic and optional visual diff returned by [`DesignEngine::diff`] and [`DesignEngine::diff_with_backend`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignDiffResult {
    /// Structural property-level diff between base and head documents (or subtrees).
    pub semantic: DiffReport,
    /// Per-pixel visual diff when `visual` was `true`; `None` otherwise.
    pub visual: Option<PixelDiffReport>,
    /// Deduplicated capability and backend-fallback diagnostics collected during visual rendering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
    /// Backend that rendered the base (left) image when `visual` was `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_used: Option<ResolvedRenderBackend>,
    /// Backend that rendered the head (right) image when `visual` was `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_used_right: Option<ResolvedRenderBackend>,
}

/// Options controlling mode and viewport combinations evaluated by [`DesignEngine::sweep_matrix`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MatrixSweepOptions {
    /// Enumerate every combination of collection modes in the document.
    pub all_modes: bool,
    /// Enumerate all viewports declared in `akdesign.toml` when `viewports` is empty.
    pub all_viewports: bool,
    /// Base theme overlay merged beneath each cell's active modes.
    pub overlay: Option<ThemeOverlay>,
    /// Explicit viewports to sweep (takes precedence over `all_viewports`).
    pub viewports: Vec<ViewportSpec>,
    /// Per-call ceiling on total `(mode, viewport)` cells; falls back to engine/manifest `max_matrix`.
    pub max_matrix: Option<usize>,
    /// When `Some`, runs [`crate::lint::lint_view`] on every cell with this configuration.
    pub lint_config: Option<LintConfig>,
    /// When `true`, runs overlap detection on every cell.
    pub check_overlaps: bool,
    /// When `true`, compiles each cell to a cached `.fig` artifact.
    pub compile_fig: bool,
}

/// Evaluation results for one `(active_modes, viewport)` cell in a [`MatrixSweepReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatrixSweepCell {
    /// Resolved collection-to-mode map active in this cell.
    pub active_modes: BTreeMap<String, String>,
    /// Viewport applied in this cell, if any.
    pub viewport: Option<ViewportSpec>,
    /// Cached `.fig` artifact when `compile_fig` was enabled.
    pub artifact: Option<CompiledFigArtifact>,
    /// Lint findings when `lint_config` was supplied.
    pub lint: Option<LintReport>,
    /// Overlap analysis when `check_overlaps` was enabled.
    pub overlaps: Option<OverlapAnalysis>,
    /// What the build of this cell reports; empty without `compile_fig`.
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

/// Aggregate report returned by [`DesignEngine::sweep_matrix`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatrixSweepReport {
    /// Total number of `(mode, viewport)` combinations evaluated.
    pub total_combinations: usize,
    /// Effective matrix ceiling enforced for this sweep.
    pub max_matrix: usize,
    /// Per-combination results in deterministic iteration order.
    pub cells: Vec<MatrixSweepCell>,
}

/// High-level workspace engine combining jailed I/O, transactional commits, compilation, layout, rasterization, linting, and MCP service methods.
pub struct DesignEngine {
    fs: JailedFs,
    tx: TxManager,
    shaper: CosmicTextShaper,
    icons: LucideIconResolver,
    config: DesignEngineConfig,
}

impl fmt::Debug for DesignEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesignEngine")
            .field("fs", &self.fs)
            .field("tx", &self.tx)
            .field("icons", &self.icons)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

struct CompiledFigBytes {
    artifact: CompiledFigArtifact,
    fig_bytes: Vec<u8>,
    guard: MemoryReservation,
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
}

struct CompiledFig {
    artifact: CompiledFigArtifact,
    diagnostics: Vec<CapabilityDiagnostic>,
}

struct CompileFigOptions<'a> {
    eff_overlay: Option<&'a ThemeOverlay>,
    theme_sha256: Option<&'a str>,
    viewport: Option<&'a ViewportSpec>,
    precomputed_resolved: Option<&'a ResolvedView>,
    persist_cache: bool,
}

struct RenderedPngPayload {
    png_bytes: Vec<u8>,
    diagnostics: Vec<CapabilityDiagnostic>,
    backend_used: ResolvedRenderBackend,
    png_guard: ReservationHandle,
}

struct LoadedDocAndPng {
    doc: AkDesignDocument,
    png: Option<RenderedPngPayload>,
}

pub(super) struct DiffPixelInputs {
    pub(super) artifact: CompiledFigArtifact,
    pub(super) rgba_a: RgbaImage,
    pub(super) rgba_b: RgbaImage,
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
    pub(super) effective_limits: DesignLimits,
    pub(super) effective_budget: RequestMemoryBudget,
}

impl DesignEngine {
    /// Opens a workspace engine rooted at `root` with [`DesignEngineConfig::default`].
    ///
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::UnsupportedPlatformJail`], or [`DesignError::Io`] if the jail or transaction manager cannot be initialized.
    pub fn new(root: impl AsRef<Path>) -> DesignResult<Self> {
        Self::with_config(root, DesignEngineConfig::default())
    }

    /// Opens a workspace engine rooted at `root` with explicit `config`.
    ///
    /// Clamps all limit fields to hard ceilings except `limits.max_peak_request_bytes`, which is rejected if above [`MAX_PEAK_REQUEST_BYTES`].
    ///
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if `max_peak_request_bytes` exceeds [`MAX_PEAK_REQUEST_BYTES`], or jail/transaction initialization errors.
    pub fn with_config(
        root: impl AsRef<Path>,
        mut config: DesignEngineConfig,
    ) -> DesignResult<Self> {
        if config.limits.max_peak_request_bytes > MAX_PEAK_REQUEST_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: config.limits.max_peak_request_bytes as u64,
                max: MAX_PEAK_REQUEST_BYTES as u64,
            });
        }
        config.limits = config.limits.clamped_to_hard_ceilings();
        let root = root.as_ref();
        let fs = JailedFs::new_with_limits(root, config.limits)?;
        let tx = TxManager::new(root)?;
        Ok(Self {
            fs,
            tx,
            shaper: CosmicTextShaper::with_font_dirs(),
            icons: LucideIconResolver::new(),
            config,
        })
    }

    /// Constructs a workspace engine from a caller-verified Unix directory file descriptor.
    ///
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if `max_peak_request_bytes` exceeds [`MAX_PEAK_REQUEST_BYTES`], [`DesignError::PathOutsideRoot`] if `root_fd` is not a directory, or [`DesignError::Io`].
    #[cfg(unix)]
    pub fn from_verified_root_fd(
        root_display: String,
        root_fd: OwnedFd,
        mut config: DesignEngineConfig,
    ) -> DesignResult<Self> {
        if config.limits.max_peak_request_bytes > MAX_PEAK_REQUEST_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: config.limits.max_peak_request_bytes as u64,
                max: MAX_PEAK_REQUEST_BYTES as u64,
            });
        }
        config.limits = config.limits.clamped_to_hard_ceilings();
        let tx_fd = root_fd.try_clone()?;
        let fs = JailedFs::from_root_fd(root_display.clone(), root_fd)?.with_limits(config.limits);
        let tx = TxManager::from_root_fd_with_display(root_display, tx_fd)?;
        Ok(Self {
            fs,
            tx,
            shaper: CosmicTextShaper::with_font_dirs(),
            icons: LucideIconResolver::new(),
            config,
        })
    }

    pub(crate) fn fs_for_limits(&self, limits: &DesignLimits) -> DesignResult<JailedFs> {
        let clamped = limits.clamped_to_hard_ceilings();
        #[cfg(unix)]
        {
            let fd = self.fs.clone_root_fd()?;
            Ok(JailedFs::from_root_fd(self.fs.root_display(), fd)?.with_limits(clamped))
        }
        #[cfg(not(unix))]
        {
            JailedFs::new_with_limits(self.fs.root_display(), clamped)
        }
    }

    /// Reads `akdesign.toml` under a workspace read lock and returns its digest precondition and resolved [`DesignLimits`].
    ///
    /// # Errors
    /// Returns [`DesignError::Parse`], [`DesignError::Validation`], [`DesignError::LimitExceeded`], [`DesignError::Merge`] if modified concurrently, or [`DesignError::Io`].
    pub fn peek_manifest_snapshot(&self) -> DesignResult<crate::linker::PeekedManifestSnapshot> {
        self.tx.with_read_lock(|| self.peek_manifest_under_fence())
    }

    /// Runs `f` while holding a workspace read lock and passing the verified manifest snapshot.
    ///
    /// # Errors
    /// Propagates lock, manifest-peek, or closure errors.
    pub fn with_peeked_read_fence<T>(
        &self,
        mut f: impl FnMut(&crate::linker::PeekedManifestSnapshot) -> DesignResult<T>,
    ) -> DesignResult<T> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            f(&peeked)
        })
    }

    /// Returns the effective [`DesignLimits`] resolved from engine config and `akdesign.toml`.
    ///
    /// # Errors
    /// Propagates errors from [`Self::peek_manifest_snapshot`].
    pub fn peek_effective_limits(&self) -> DesignResult<DesignLimits> {
        Ok(self.peek_manifest_snapshot()?.effective_limits)
    }

    /// Reads workspace-relative `rel_path` up to `max_bytes` using a jail configured with `limits`.
    ///
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::NotFound`], [`DesignError::LimitExceeded`], or [`DesignError::Io`].
    pub fn read_workspace_bytes_with_limits(
        &self,
        rel_path: &str,
        limits: &DesignLimits,
        max_bytes: usize,
    ) -> DesignResult<Vec<u8>> {
        self.fs_for_limits(limits)?.read_bytes(rel_path, max_bytes)
    }

    /// Walks the workspace (skipping `.akort`, `.git`, `target`, `node_modules`) and hashes every file under `limits`.
    ///
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] on file count or byte total caps, [`DesignError::PathOutsideRoot`], or [`DesignError::Io`].
    pub fn collect_workspace_digests_for_limits(
        &self,
        limits: &DesignLimits,
    ) -> DesignResult<BTreeMap<String, FileDigest>> {
        self.collect_workspace_digests_with_limits(limits)
    }

    /// Collects workspace file digests under `peeked.effective_limits` and verifies `akdesign.toml` still matches `peeked`.
    ///
    /// # Errors
    /// Returns [`DesignError::Merge`] if `akdesign.toml` changed after `peeked`, or errors from digest collection.
    pub fn collect_and_verify_workspace_digests(
        &self,
        peeked: &crate::linker::PeekedManifestSnapshot,
    ) -> DesignResult<BTreeMap<String, FileDigest>> {
        let digests = self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
        Self::verify_manifest_digest_against_peeked(&digests, peeked)?;
        Ok(digests)
    }

    /// Returns the engine's jailed workspace filesystem.
    pub fn fs(&self) -> &JailedFs {
        &self.fs
    }

    /// Returns the engine's atomic transaction manager.
    pub fn tx(&self) -> &TxManager {
        &self.tx
    }

    /// Returns the engine's clamped configuration.
    pub fn config(&self) -> &DesignEngineConfig {
        &self.config
    }

    /// Returns the engine's base [`DesignLimits`] (before workspace manifest overrides).
    pub fn limits(&self) -> &DesignLimits {
        &self.config.limits
    }

    /// Returns the configured default maximum matrix cell count.
    pub fn max_matrix(&self) -> usize {
        self.config.max_matrix
    }

    /// Returns the engine's [`CosmicTextShaper`] loaded with bundled fonts and `OPENPENCIL_FONT_DIRS`.
    pub fn shaper(&self) -> &CosmicTextShaper {
        &self.shaper
    }

    /// Returns the engine's bundled [`LucideIconResolver`].
    pub fn icons(&self) -> &LucideIconResolver {
        &self.icons
    }

    /// Loads any `theme_file` referenced by `overlay` and merges it with explicit mode/token overrides against `doc`, returning `(merged_overlay, theme_file_sha256)`.
    ///
    /// # Errors
    /// Returns [`DesignError::Validation`], [`DesignError::Parse`], [`DesignError::PathOutsideRoot`], [`DesignError::Merge`] on concurrent edits, or [`DesignError::Io`].
    pub fn resolve_effective_overlay(
        &self,
        doc: &AkDesignDocument,
        overlay: Option<&ThemeOverlay>,
    ) -> DesignResult<(Option<ThemeOverlay>, Option<String>)> {
        self.resolve_effective_overlay_with_limits(doc, overlay, &self.config.limits)
    }

    pub(super) fn resolve_effective_overlay_with_limits(
        &self,
        doc: &AkDesignDocument,
        overlay: Option<&ThemeOverlay>,
        limits: &DesignLimits,
    ) -> DesignResult<(Option<ThemeOverlay>, Option<String>)> {
        let Some(explicit) = overlay else {
            return Ok((None, None));
        };
        let limits = limits.clamped_to_hard_ceilings();

        if let Some(rel_path) = explicit.theme_file.as_deref() {
            if rel_path.trim().is_empty() {
                return Err(DesignError::Validation(
                    "theme_file must not be empty".to_owned(),
                ));
            }
            let (raw_bytes, digest) =
                self.read_snapshot_with_digest(rel_path, limits.max_source_bytes)?;
            let raw = String::from_utf8(raw_bytes).map_err(|err| {
                DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
            })?;
            let theme_sha256 = digest.sha256;
            let parsed =
                parse_source_with_limits(&raw, Some(rel_path), ParseMode::LosslessImport, &limits)?;

            let mut file_overlay = ThemeOverlay::default();
            for (col_name, col) in &parsed.document.collections {
                for (var_name, var_def) in &col.variables {
                    let chosen = var_def
                        .values_by_mode
                        .get(&col.default_mode)
                        .or_else(|| var_def.values_by_mode.values().next());
                    if let Some(val) = chosen {
                        file_overlay
                            .token_overrides
                            .insert(format!("{col_name}.{var_name}"), val.clone());
                    }
                }
            }

            let mut merged = merge_theme_overlays_for_doc(doc, &[file_overlay, explicit.clone()])?;
            merged.theme_file = Some(rel_path.to_owned());
            return Ok((Some(merged), Some(theme_sha256)));
        }

        if explicit.active_modes.is_empty() && explicit.token_overrides.is_empty() {
            return Ok((None, None));
        }

        let merged = merge_theme_overlays_for_doc(doc, std::slice::from_ref(explicit))?;
        Ok((Some(merged), None))
    }

    /// Expands instances, resolves variable bindings, and computes layout for `doc` under base engine limits.
    ///
    /// # Errors
    /// Returns [`DesignError::Validation`], [`DesignError::Layout`], or [`DesignError::LimitExceeded`].
    pub fn resolve_linked_view(
        &self,
        doc: &AkDesignDocument,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<ResolvedView> {
        self.resolve_linked_view_with_limits(doc, overlay, viewport, &self.config.limits)
    }

    pub(super) fn resolve_linked_view_with_limits(
        &self,
        doc: &AkDesignDocument,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        limits: &DesignLimits,
    ) -> DesignResult<ResolvedView> {
        resolve_document_view(doc, overlay, viewport, &self.shaper, limits)
    }

    /// Resolves the union of the page roots that contain `targets`; `None` is the whole document.
    pub(super) fn resolve_linked_view_scoped(
        &self,
        doc: &AkDesignDocument,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        limits: &DesignLimits,
        targets: Option<&[&str]>,
    ) -> DesignResult<ResolvedView> {
        resolve_scoped_view(doc, overlay, viewport, &self.shaper, limits, targets)
    }

    /// Recovers or rolls back any unfinished atomic transactions left under `.akort/tx/`.
    ///
    /// # Errors
    /// Returns [`DesignError::Io`] or [`DesignError::Validation`] if transaction metadata cannot be read or replayed.
    pub fn recover_transactions(&self) -> DesignResult<RecoveryReport> {
        self.tx.recover_transactions()
    }

    /// Initializes a polling [`WorkspaceWatcher`] snapshotting the workspace under a read lock.
    ///
    /// # Errors
    /// Returns manifest, limit, or filesystem scan errors.
    pub fn watch(&self, config: WatchConfig) -> DesignResult<WorkspaceWatcher> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            WorkspaceWatcher::new_with_limits(&fs, config.clone(), &peeked.effective_limits)
        })
    }

    /// Polls `watcher` for workspace changes and recompiles its entrypoint to `.fig` if needed.
    ///
    /// Advances `watcher` only when the tick succeeds.
    ///
    /// # Errors
    /// Propagates scan, link, or `.fig` compilation errors.
    pub fn watch_tick(
        &self,
        watcher: &mut WorkspaceWatcher,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<WatchTickResult> {
        let entrypoint = watcher.config().entrypoint.clone();
        let (next_watcher, tick_result) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let mut candidate = watcher.clone();
            let result = candidate.poll_and_recompile_with_limits(
                &fs,
                &peeked.effective_limits,
                |_changes| {
                    let compiled = self.compile_fig_artifact_with_peeked(
                        &entrypoint,
                        overlay,
                        viewport,
                        &effective_budget,
                        &peeked,
                    )?;
                    Ok(compiled.artifact)
                },
                None::<fn(&WatchChanges, &CompiledFigArtifact) -> DesignResult<()>>,
            )?;
            Ok((candidate, result))
        })?;
        *watcher = next_watcher;
        Ok(tick_result)
    }
}

pub(super) fn diff_rgba_normalized(
    rgba_a: &RgbaImage,
    rgba_b: &RgbaImage,
    opts: DiffOptions,
    budget: &RequestMemoryBudget,
) -> DesignResult<PixelDiffReport> {
    let (mut report, _) =
        diff_rgba_with_bounds_precharged(rgba_a, rgba_b, true, true, opts, budget)?;
    report.normalize();
    Ok(report)
}

fn into_png_payload(output: RasterOutput) -> RenderedPngPayload {
    RenderedPngPayload {
        png_bytes: output.png_bytes,
        diagnostics: output.diagnostics,
        backend_used: output.backend_used,
        png_guard: output.budget_guard,
    }
}

pub(super) fn scope_cache_key_for_limits(base_key: &str, limits: &DesignLimits) -> String {
    if *limits == DesignLimits::default() {
        return base_key.to_owned();
    }
    let payload = format!(
        "limits-v1:{base_key}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{:?}",
        limits.max_fig_input_bytes,
        limits.max_zip_uncompressed_bytes,
        limits.max_zip_entries,
        limits.max_kiwi_decompressed_bytes,
        limits.max_zstd_window_bytes,
        limits.max_schema_defs,
        limits.max_node_changes,
        limits.max_ast_depth,
        limits.max_nodes,
        limits.max_artboards,
        limits.max_image_edge,
        limits.max_image_decoded_bytes,
        limits.max_expanded_instances,
        limits.max_instance_depth,
        limits.max_render_edge,
        limits.max_render_pixels,
        limits.max_peak_request_bytes,
        limits.max_fig_container_bytes,
    );
    sha256_hex(payload.as_bytes())
}

pub(super) fn enforce_render_limits_before_raster(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    assets: &AssetStore,
    node_id: Option<&str>,
    req: &RenderRequest,
    limits: &DesignLimits,
) -> DesignResult<()> {
    if !req.scale.is_finite() || req.scale <= 0.0 {
        return Err(DesignError::InvalidParams(format!(
            "invalid raster scale {}: expected finite positive number",
            req.scale
        )));
    }
    let (_, _, base_w, base_h) = if let Some(raw) = node_id {
        let target_id = resolve_target_node_id(doc, resolved, raw)?;
        if let Some(page) = doc.pages.iter().find(|p| p.id == target_id) {
            compute_page_crop_bounds(doc, resolved, page)
        } else {
            let target = resolve_standalone_target(doc, resolved, &target_id)
                .ok_or_else(|| DesignError::NotFound(format!("node `{target_id}` not found")))?;
            target.crop_bounds
        }
    } else {
        let page = doc.pages.first().ok_or_else(|| {
            DesignError::NotFound("document contains no pages to render".to_owned())
        })?;
        compute_page_crop_bounds(doc, resolved, page)
    };
    let (px_w, px_h, _) = RasterOptions {
        scale: req.scale,
        max_edge: req.max_edge,
        ..RasterOptions::default()
    }
    .surface_size(base_w.max(1.0), base_h.max(1.0))?;
    if px_w > limits.max_render_edge || px_h > limits.max_render_edge {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: u64::from(px_w.max(px_h)),
            max: u64::from(limits.max_render_edge),
        });
    }
    let of_backend = pixel_limit(req.backend);
    let limit = if limits.max_render_pixels < of_backend.max {
        PixelLimit {
            max: limits.max_render_pixels,
            ..PixelLimit::GPU
        }
    } else {
        of_backend
    };
    limit.check([px_w, px_h])?;
    enforce_image_limits(assets, limits)
}

const IMAGE_HEADER_PREFIX_BYTES: u64 = 64 * 1024;

struct ImageHeader {
    width: u32,
    height: u32,
    /// Non-interlaced PNGs are box-reduced by a power of two while decoding.
    reducible: bool,
}

fn enforce_image_limits(assets: &AssetStore, limits: &DesignLimits) -> DesignResult<()> {
    if limits.max_image_edge >= MAX_IMAGE_EDGE
        && limits.max_image_decoded_bytes >= MAX_IMAGE_DECODED_BYTES
    {
        return Ok(());
    }
    for bytes in assets.blobs.values() {
        if let Some(header) = probe_image_header(bytes) {
            enforce_image_header_limits(&header, limits)?;
        }
    }
    for (hash, source) in &assets.lazy_sources {
        if !assets.blobs.contains_key(hash)
            && let Some(header) = probe_streamed_image_header(source)?
        {
            enforce_image_header_limits(&header, limits)?;
        }
    }
    Ok(())
}

fn probe_image_header(bytes: &[u8]) -> Option<ImageHeader> {
    const PNG_INTERLACE_OFFSET: usize = 28;
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) {
        return None;
    }
    let (width, height) = reader.into_dimensions().ok()?;
    (width > 0 && height > 0).then(|| ImageHeader {
        width,
        height,
        reducible: format == ImageFormat::Png && bytes.get(PNG_INTERLACE_OFFSET) == Some(&0),
    })
}

/// Grows the prefix only when metadata pushes the dimensions past it.
fn probe_streamed_image_header(source: &AssetSourceHandle) -> DesignResult<Option<ImageHeader>> {
    let max = MAX_IMAGE_ENCODED_BYTES as u64;
    let mut reader = source.open()?.reader;
    let mut prefix = Vec::new();
    let mut target = IMAGE_HEADER_PREFIX_BYTES;
    loop {
        let wanted = target - prefix.len() as u64;
        let read = reader
            .by_ref()
            .take(wanted)
            .read_to_end(&mut prefix)
            .map_err(design_from_io)?;
        let header = probe_image_header(&prefix);
        if header.is_some() || (read as u64) < wanted {
            return Ok(header);
        }
        if target >= max {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_ENCODED_BYTES",
                actual: source.byte_len(),
                max,
            });
        }
        target = target.saturating_mul(2).min(max);
    }
}

fn enforce_image_header_limits(header: &ImageHeader, limits: &DesignLimits) -> DesignResult<()> {
    let edge = header.width.max(header.height);
    if edge > limits.max_image_edge {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_EDGE",
            actual: u64::from(edge),
            max: u64::from(limits.max_image_edge),
        });
    }
    let max = limits.max_image_decoded_bytes as u64;
    let decoded_at = |shift: u32| {
        u64::from(header.width.div_ceil(1 << shift))
            .saturating_mul(u64::from(header.height.div_ceil(1 << shift)))
            .saturating_mul(4)
    };
    let max_shift = if header.reducible { edge.ilog2() } else { 0 };
    if (0..=max_shift).any(|shift| decoded_at(shift) <= max) {
        return Ok(());
    }
    Err(DesignError::LimitExceeded {
        limit: "MAX_IMAGE_DECODED_BYTES",
        actual: decoded_at(0),
        max,
    })
}

#[cfg(test)]
mod image_limit_tests {
    use super::*;
    use crate::ir::{AssetSnapshot, AssetStream, AssetStreamSource};

    struct Source {
        bytes: Vec<u8>,
        corrupt: bool,
    }

    struct FailingReader;

    impl std::io::Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "crc mismatch",
            ))
        }
    }

    impl AssetStreamSource for Source {
        fn byte_len(&self) -> u64 {
            self.bytes.len() as u64
        }

        fn open(&self) -> DesignResult<AssetStream<'_>> {
            let mut stream = AssetStream::from_slice(&self.bytes);
            if self.corrupt {
                stream.reader = Box::new(FailingReader);
            }
            Ok(stream)
        }
    }

    fn encode(format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(64, 32)
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    fn interlaced_png() -> Vec<u8> {
        let mut png = encode(ImageFormat::Png);
        png[28] = 1;
        let crc = crc32fast::hash(&png[12..29]);
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        png
    }

    fn jpeg_with_large_metadata() -> Vec<u8> {
        let mut jpeg = encode(ImageFormat::Jpeg);
        let mut segments = Vec::new();
        for _ in 0..3 {
            segments.extend_from_slice(&[0xFF, 0xFE, 0xFF, 0xFF]);
            segments.resize(segments.len() + 0xFFFD, 0);
        }
        jpeg.splice(2..2, segments);
        jpeg
    }

    fn lazy_store(bytes: Vec<u8>, corrupt: bool) -> AssetStore {
        let mut store = AssetStore::new();
        let source = AssetSourceHandle::new(Source { bytes, corrupt });
        store.insert_lazy("a", source, AssetSnapshot::default());
        store
    }

    fn check_both(bytes: Vec<u8>, limits: &DesignLimits) -> Option<&'static str> {
        let mut blob = AssetStore::new();
        blob.insert("a", bytes.clone(), AssetSnapshot::default());
        let [blob, lazy] =
            [blob, lazy_store(bytes, false)].map(|store| {
                match enforce_image_limits(&store, limits) {
                    Ok(()) => None,
                    Err(DesignError::LimitExceeded { limit, .. }) => Some(limit),
                    Err(err) => panic!("unexpected error: {err}"),
                }
            });
        assert_eq!(blob, lazy, "blob and lazy assets must agree");
        blob
    }

    #[test]
    fn blob_and_lazy_images_share_edge_and_decoded_limits() {
        let edge = DesignLimits {
            max_image_edge: 63,
            ..DesignLimits::default()
        };
        let decoded = DesignLimits {
            max_image_decoded_bytes: 64 * 32 * 4 - 1,
            ..DesignLimits::default()
        };
        let png = encode(ImageFormat::Png);
        assert_eq!(check_both(png.clone(), &edge), Some("MAX_IMAGE_EDGE"));
        assert_eq!(check_both(png, &decoded), None);
        for bytes in [
            interlaced_png(),
            encode(ImageFormat::Jpeg),
            encode(ImageFormat::WebP),
            jpeg_with_large_metadata(),
        ] {
            assert_eq!(check_both(bytes, &decoded), Some("MAX_IMAGE_DECODED_BYTES"));
        }
    }

    #[test]
    fn lazy_read_errors_are_propagated() {
        let limits = DesignLimits {
            max_image_edge: 63,
            ..DesignLimits::default()
        };
        let store = lazy_store(encode(ImageFormat::Png), true);
        let err = enforce_image_limits(&store, &limits).unwrap_err();
        assert!(matches!(err, DesignError::Io(_)), "{err}");
    }
}
