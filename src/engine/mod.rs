pub mod cache;
pub mod commit;
pub mod watch;

mod author;
mod compile;
mod filter;
mod load;
mod mcp_service;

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
pub use watch::{WatchChanges, WatchConfig, WatchTickResult, WorkspaceWatcher};

use std::collections::BTreeMap;
use std::fmt;
#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::assets::AssetValidationResult;
use crate::error::{DesignError, DesignResult};
use crate::fs::JailedFs;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, CompiledFigArtifact, DiffReport, ParseMode,
    PixelDiffReport, ResolvedView, ThemeOverlay, ViewportSpec,
};
use crate::lang::parse_source;
use crate::layout::{TaffyLayoutEngine, compute_world_transforms};
use crate::limits::{
    DEFAULT_MAX_MATRIX, DesignLimits, MAX_PEAK_REQUEST_BYTES, MemoryReservation,
    RequestMemoryBudget, ReservationHandle,
};
use crate::lint::{LintConfig, LintReport, OverlapAnalysis};
use crate::raster::RasterOutput;
use crate::scene::{expand_scene, validate_tree};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::traits::LayoutEngine as _;
use crate::variables::{merge_theme_overlays_for_doc, resolve_view_bindings};

const DIGEST_IGNORE_DIRS: &[&str] = &[".akort", ".git", "target", "node_modules"];
const SSIM_CHECK_DISABLED: f64 = -1.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignEngineConfig {
    pub limits: DesignLimits,
    pub max_matrix: usize,
}

impl Default for DesignEngineConfig {
    fn default() -> Self {
        Self {
            limits: DesignLimits::default(),
            max_matrix: DEFAULT_MAX_MATRIX,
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
}

impl Default for RenderRequest {
    fn default() -> Self {
        Self {
            overlay: None,
            viewport: None,
            scale: 1.0,
            max_edge: None,
            background: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderResult {
    pub artifact: CompiledFigArtifact,
    pub output: RasterOutput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignDiffResult {
    pub semantic: DiffReport,
    pub visual: Option<PixelDiffReport>,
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
    png_guard: ReservationHandle,
}

struct LoadedDocAndPng {
    doc: AkDesignDocument,
    png: Option<RenderedPngPayload>,
}

impl DesignEngine {
    pub fn new(root: impl AsRef<Path>) -> DesignResult<Self> {
        Self::with_config(root, DesignEngineConfig::default())
    }

    pub fn with_config(root: impl AsRef<Path>, config: DesignEngineConfig) -> DesignResult<Self> {
        if config.limits.max_peak_request_bytes > MAX_PEAK_REQUEST_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: config.limits.max_peak_request_bytes as u64,
                max: MAX_PEAK_REQUEST_BYTES as u64,
            });
        }
        let root = root.as_ref();
        let fs = JailedFs::new(root)?;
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
        config: DesignEngineConfig,
    ) -> DesignResult<Self> {
        if config.limits.max_peak_request_bytes > MAX_PEAK_REQUEST_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: config.limits.max_peak_request_bytes as u64,
                max: MAX_PEAK_REQUEST_BYTES as u64,
            });
        }
        let tx_fd = root_fd.try_clone()?;
        let fs = JailedFs::from_root_fd(root_display.clone(), root_fd)?;
        let tx = TxManager::from_root_fd_with_display(root_display, tx_fd)?;
        Ok(Self {
            fs,
            tx,
            shaper: CosmicTextShaper::new(),
            icons: LucideIconResolver::new(),
            config,
        })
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
        let Some(explicit) = overlay else {
            return Ok((None, None));
        };

        if let Some(rel_path) = explicit.theme_file.as_deref() {
            if rel_path.trim().is_empty() {
                return Err(DesignError::Validation(
                    "theme_file must not be empty".to_owned(),
                ));
            }
            let (raw_bytes, digest) =
                self.read_snapshot_with_digest(rel_path, self.config.limits.max_source_bytes)?;
            let raw = String::from_utf8(raw_bytes).map_err(|err| {
                DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
            })?;
            let theme_sha256 = digest.sha256;
            let parsed = parse_source(&raw, Some(rel_path), ParseMode::LosslessImport)?;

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
        validate_tree(doc)?;

        let mut instances = BTreeMap::new();
        for page in &doc.pages {
            let expanded = expand_scene(doc, &page.id)?;
            instances.extend(expanded);
        }

        let (tokens, bindings) = resolve_view_bindings(doc, &instances, overlay)?;
        let active_modes = tokens.active_modes.clone();

        let mut resolved = ResolvedView {
            active_modes,
            viewport: viewport.cloned(),
            tokens,
            bindings,
            instances,
            layout: BTreeMap::new(),
            world_transforms: BTreeMap::new(),
            diagnostics: Vec::new(),
        };

        let layout_engine = TaffyLayoutEngine;
        for page in &doc.pages {
            let page_layout =
                layout_engine.compute_layout(doc, &page.id, &resolved, &self.shaper)?;
            let page_transforms = compute_world_transforms(doc, &page.id, &resolved, &page_layout)?;
            resolved.layout.extend(page_layout);
            resolved.world_transforms.extend(page_transforms);
        }

        resolved.normalize();
        Ok(resolved)
    }

    pub fn recover_transactions(&self) -> DesignResult<RecoveryReport> {
        self.tx.recover_transactions()
    }

    pub fn watch(&self, config: WatchConfig) -> DesignResult<WorkspaceWatcher> {
        self.tx
            .with_read_lock(|| WorkspaceWatcher::new(&self.fs, config.clone()))
    }

    pub fn watch_tick(
        &self,
        watcher: &mut WorkspaceWatcher,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<WatchTickResult> {
        let entrypoint = watcher.config().entrypoint.clone();
        let (next_watcher, tick_result) = self.tx.with_read_lock(|| {
            let mut candidate = watcher.clone();
            let result = candidate.poll_and_recompile(
                &self.fs,
                |_changes| {
                    let budget =
                        RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
                    let CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                    } = self.compile_fig_bytes_internal(
                        &entrypoint,
                        overlay,
                        viewport,
                        &budget,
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
