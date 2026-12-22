pub mod cache;
pub mod commit;
pub mod watch;

mod author;
mod compile;
mod filter;
mod load;
mod mcp_service;
mod render;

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
    AkDesignDocument, AssetSourceHandle, AssetStore, CapabilityDiagnostic, ColorRgba,
    CompiledFigArtifact, DiffOptions, DiffReport, ParseMode, PixelDiffReport, RenderBackend,
    ResolvedRenderBackend, ResolvedView, RgbaImage, ThemeOverlay, ViewportSpec,
};
use crate::lang::parse_source_with_limits;
use crate::layout::TaffyLayoutEngine;
use crate::layout::taffy_adapter::compute_world_transforms_with_limits;
use crate::limits::{
    DEFAULT_MAX_MATRIX, DesignLimits, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE,
    MAX_IMAGE_ENCODED_BYTES, MAX_PEAK_REQUEST_BYTES, MemoryReservation, RequestMemoryBudget,
    ReservationHandle,
};
use crate::linker::sha256_hex;
use crate::lint::{LintConfig, LintReport, OverlapAnalysis};
use crate::raster::{
    RasterOptions, RasterOutput, compute_page_crop_bounds, diff_rgba_with_bounds_precharged,
    resolve_standalone_target,
};
use crate::scene::tree::expand_scene_with_limits_and_diagnostics;
use crate::scene::validate_tree_with_limits;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::variables::merge_theme_overlays_for_doc;
use crate::variables::resolve::resolve_view_bindings_with_diagnostics;

pub(crate) use filter::resolve_target_node_id;

const DIGEST_IGNORE_DIRS: &[&str] = &[".akort", ".git", "target", "node_modules"];
const SSIM_CHECK_DISABLED: f64 = -1.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignEngineConfig {
    pub limits: DesignLimits,
    pub max_matrix: usize,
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

#[derive(Debug, Clone, PartialEq)]
pub struct CheckReport {
    pub validation: AssetValidationResult,
    pub lint: LintReport,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormatReport {
    pub formatted_files: BTreeMap<String, String>,
    pub commit: Option<CommitReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderRequest {
    pub overlay: Option<ThemeOverlay>,
    pub viewport: Option<ViewportSpec>,
    pub scale: f32,
    pub max_edge: Option<u32>,
    pub background: Option<ColorRgba>,
    #[serde(default)]
    pub backend: RenderBackend,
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
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderResult {
    pub artifact: CompiledFigArtifact,
    pub output: RasterOutput,
}

impl RenderResult {
    pub fn backend_used(&self) -> ResolvedRenderBackend {
        self.output.backend_used
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignDiffResult {
    pub semantic: DiffReport,
    pub visual: Option<PixelDiffReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_used: Option<ResolvedRenderBackend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_used_right: Option<ResolvedRenderBackend>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MatrixSweepOptions {
    pub all_modes: bool,
    pub all_viewports: bool,
    pub overlay: Option<ThemeOverlay>,
    pub viewports: Vec<ViewportSpec>,
    pub max_matrix: Option<usize>,
    pub lint_config: Option<LintConfig>,
    pub check_overlaps: bool,
    pub compile_fig: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatrixSweepCell {
    pub active_modes: BTreeMap<String, String>,
    pub viewport: Option<ViewportSpec>,
    pub artifact: Option<CompiledFigArtifact>,
    pub lint: Option<LintReport>,
    pub overlaps: Option<OverlapAnalysis>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatrixSweepReport {
    pub total_combinations: usize,
    pub max_matrix: usize,
    pub cells: Vec<MatrixSweepCell>,
}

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
    pub fn new(root: impl AsRef<Path>) -> DesignResult<Self> {
        Self::with_config(root, DesignEngineConfig::default())
    }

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
            shaper: CosmicTextShaper::new(),
            icons: LucideIconResolver::new(),
            config,
        })
    }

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
            shaper: CosmicTextShaper::new(),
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

    pub fn peek_manifest_snapshot(&self) -> DesignResult<crate::linker::PeekedManifestSnapshot> {
        self.tx.with_read_lock(|| self.peek_manifest_under_fence())
    }

    pub fn with_peeked_read_fence<T>(
        &self,
        mut f: impl FnMut(&crate::linker::PeekedManifestSnapshot) -> DesignResult<T>,
    ) -> DesignResult<T> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            f(&peeked)
        })
    }

    pub fn peek_effective_limits(&self) -> DesignResult<DesignLimits> {
        Ok(self.peek_manifest_snapshot()?.effective_limits)
    }

    pub fn read_workspace_bytes_with_limits(
        &self,
        rel_path: &str,
        limits: &DesignLimits,
        max_bytes: usize,
    ) -> DesignResult<Vec<u8>> {
        self.fs_for_limits(limits)?.read_bytes(rel_path, max_bytes)
    }

    pub fn collect_workspace_digests_for_limits(
        &self,
        limits: &DesignLimits,
    ) -> DesignResult<BTreeMap<String, FileDigest>> {
        self.collect_workspace_digests_with_limits(limits)
    }

    pub fn collect_and_verify_workspace_digests(
        &self,
        peeked: &crate::linker::PeekedManifestSnapshot,
    ) -> DesignResult<BTreeMap<String, FileDigest>> {
        let digests = self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
        Self::verify_manifest_digest_against_peeked(&digests, peeked)?;
        Ok(digests)
    }

    pub fn fs(&self) -> &JailedFs {
        &self.fs
    }

    pub fn tx(&self) -> &TxManager {
        &self.tx
    }

    pub fn config(&self) -> &DesignEngineConfig {
        &self.config
    }

    pub fn limits(&self) -> &DesignLimits {
        &self.config.limits
    }

    pub fn max_matrix(&self) -> usize {
        self.config.max_matrix
    }

    pub fn shaper(&self) -> &CosmicTextShaper {
        &self.shaper
    }

    pub fn icons(&self) -> &LucideIconResolver {
        &self.icons
    }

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

    pub fn recover_transactions(&self) -> DesignResult<RecoveryReport> {
        self.tx.recover_transactions()
    }

    pub fn watch(&self, config: WatchConfig) -> DesignResult<WorkspaceWatcher> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            WorkspaceWatcher::new_with_limits(&fs, config.clone(), &peeked.effective_limits)
        })
    }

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
                    let CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                        diagnostics: _diagnostics,
                    } = self.compile_fig_bytes_with_peeked(
                        &entrypoint,
                        overlay,
                        viewport,
                        &effective_budget,
                        &peeked,
                        true,
                    )?;
                    drop((fig_bytes, guard));
                    Ok(artifact)
                },
                None::<fn(&WatchChanges, &CompiledFigArtifact) -> DesignResult<()>>,
            )?;
            Ok((candidate, result))
        })?;
        *watcher = next_watcher;
        Ok(tick_result)
    }
}

/// Resolves instances, bindings, layout and transforms without a workspace, so wasm can share it.
pub(crate) fn resolve_document_view(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    viewport: Option<&ViewportSpec>,
    shaper: &CosmicTextShaper,
    limits: &DesignLimits,
) -> DesignResult<ResolvedView> {
    let limits = limits.clamped_to_hard_ceilings();
    validate_tree_with_limits(doc, &limits)?;

    let mut instances = BTreeMap::new();
    let mut diagnostics = Vec::new();
    for page in &doc.pages {
        let (expanded, page_diags) =
            expand_scene_with_limits_and_diagnostics(doc, &page.id, &limits)?;
        instances.extend(expanded);
        extend_diagnostics_dedup(&mut diagnostics, page_diags);
    }

    let (tokens, bindings, binding_diags) =
        resolve_view_bindings_with_diagnostics(doc, &instances, overlay)?;
    extend_diagnostics_dedup(&mut diagnostics, binding_diags);
    let active_modes = tokens.active_modes.clone();

    let mut resolved = ResolvedView {
        active_modes,
        viewport: viewport.cloned(),
        tokens,
        bindings,
        instances,
        layout: BTreeMap::new(),
        world_transforms: BTreeMap::new(),
        diagnostics,
    };

    let layout_engine = TaffyLayoutEngine;
    for page in &doc.pages {
        let page_layout =
            layout_engine.compute_layout_with_limits(doc, &page.id, &resolved, shaper, &limits)?;
        let page_transforms =
            compute_world_transforms_with_limits(doc, &page.id, &resolved, &page_layout, &limits)?;
        resolved.layout.extend(page_layout);
        resolved.world_transforms.extend(page_transforms);
    }

    resolved.normalize();
    Ok(resolved)
}

pub(super) fn extend_diagnostics_dedup(
    dst: &mut Vec<CapabilityDiagnostic>,
    src: Vec<CapabilityDiagnostic>,
) {
    for diag in src {
        if !dst.iter().any(|existing| {
            existing.code == diag.code
                && existing.node_id == diag.node_id
                && existing.message == diag.message
        }) {
            dst.push(diag);
        }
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
        "limits-v1:{base_key}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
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
    let pixels = u64::from(px_w) * u64::from(px_h);
    if pixels > limits.max_render_pixels {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_RENDER_PIXELS",
            actual: pixels,
            max: limits.max_render_pixels,
        });
    }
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
