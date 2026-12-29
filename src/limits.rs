//! Resource limits, hard ceilings, and RAII per-request memory accounting.
//!
//! Defines default `MAX_*` limits, non-overridable `HARD_MAX_*` ceilings, [`DesignLimits`],
//! [`RequestMemoryBudget`], [`MemoryReservation`], [`ReservationHandle`], and image decode
//! estimators ([`estimate_image_decode_scratch_bytes`], [`estimate_image_decode_total_bytes`]).
//! Exceeding any cap returns [`DesignError::LimitExceeded`]. Default [`MAX_PEAK_REQUEST_BYTES`]
//! is 512 MiB; CPU renders cap at [`MAX_CPU_RENDER_PIXELS`] (33,554,432 px) and GPU renders at
//! [`MAX_RENDER_PIXELS`] (67,108,864 px).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};

mod window;

pub use window::MemoryWindow;

pub const MAX_FIG_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ZIP_UNCOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ZIP_ENTRIES: usize = 1_024;
pub const MAX_KIWI_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ZSTD_WINDOW_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SCHEMA_DEFS: usize = 2_048;
pub const MAX_NODE_CHANGES: usize = 50_000;
pub const MAX_KIWI_SCAN_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_KIWI_SCAN_RECORDS: usize = 50_000;
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_AST_DEPTH: usize = 128;
pub const MAX_NODES: usize = 5_000;
pub const MAX_ARTBOARDS: usize = 64;
pub const MAX_PROJECT_FILES: usize = 256;
pub const MAX_PROJECT_TOTAL_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_IMAGE_EDGE: u32 = 16_384;
pub const MAX_IMAGE_ENCODED_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE_DECODED_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_POLYGON_SIDES: u32 = 1_024;
pub const MAX_EXPANDED_INSTANCES: usize = 10_000;
pub const MAX_INSTANCE_DEPTH: usize = 32;
pub const MAX_RENDER_EDGE: u32 = 16_384;
/// Most pixels of one picture, which only the GPU may draw.
pub const MAX_RENDER_PIXELS: u64 = 67_108_864;
/// Most pixels of one picture that the CPU draws.
pub const MAX_CPU_RENDER_PIXELS: u64 = 33_554_432;
pub const MAX_PEAK_REQUEST_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_OVERLAP_CHECKS: usize = 100_000;
pub const MAX_OVERLAP_REPORTS: usize = 500;
pub const DEFAULT_MAX_MATRIX: usize = 16;
pub const MAX_MCP_REQUEST_BYTES: usize = 256 * 1024;
pub const MAX_MCP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_INSPECTOR_JSON_BYTES: usize = 1024 * 1024;
pub const MAX_INSPECTOR_DEPTH: usize = 16;

pub const HARD_MAX_FIG_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const HARD_MAX_ZIP_UNCOMPRESSED_BYTES: usize = 128 * 1024 * 1024;
pub const HARD_MAX_ZIP_ENTRIES: usize = 8_192;
pub const HARD_MAX_KIWI_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
pub const HARD_MAX_ZSTD_WINDOW_BYTES: usize = 16 * 1024 * 1024;
pub const HARD_MAX_SCHEMA_DEFS: usize = 8_192;
pub const HARD_MAX_NODE_CHANGES: usize = 100_000;
pub const HARD_MAX_KIWI_SCAN_BYTES: usize = 256 * 1024 * 1024;
pub const HARD_MAX_KIWI_SCAN_RECORDS: usize = 500_000;
pub const HARD_MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;
pub const HARD_MAX_AST_DEPTH: usize = 256;
pub const HARD_MAX_NODES: usize = 100_000;
pub const HARD_MAX_ARTBOARDS: usize = 2_048;
pub const HARD_MAX_PROJECT_FILES: usize = 4_096;
pub const HARD_MAX_PROJECT_TOTAL_BYTES: usize = 256 * 1024 * 1024;
pub const HARD_MAX_IMAGE_EDGE: u32 = 16_384;
pub const HARD_MAX_IMAGE_DECODED_BYTES: usize = 128 * 1024 * 1024;
pub const HARD_MAX_EXPANDED_INSTANCES: usize = 200_000;
pub const HARD_MAX_INSTANCE_DEPTH: usize = 64;
pub const HARD_MAX_RENDER_EDGE: u32 = 16_384;
pub const HARD_MAX_RENDER_PIXELS: u64 = 67_108_864;
pub const HARD_MAX_PEAK_REQUEST_BYTES: usize = 512 * 1024 * 1024;
pub const HARD_MAX_OVERLAP_CHECKS: usize = 500_000;
pub const HARD_MAX_OVERLAP_REPORTS: usize = 2_000;
pub const HARD_MAX_DEFAULT_MAX_MATRIX: usize = 256;
pub const HARD_MAX_MCP_REQUEST_BYTES: usize = 1024 * 1024;
pub const HARD_MAX_MCP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const HARD_MAX_INSPECTOR_JSON_BYTES: usize = 1024 * 1024;
pub const HARD_MAX_INSPECTOR_DEPTH: usize = 16;

/// Per-operation resource caps enforced across parsing, linking, Kiwi I/O, rendering, and MCP.
///
/// Every field except `max_fig_container_bytes` is clamped to `1..=HARD_MAX_*` by
/// [`Self::clamped_to_hard_ceilings`]. Defaults come from the `MAX_*` constants in this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignLimits {
    /// Maximum in-memory `.fig` input buffer in bytes (default 16 MiB, hard max 64 MiB).
    pub max_fig_input_bytes: usize,
    /// Maximum total uncompressed bytes across a ZIP archive (default 64 MiB, hard max 128 MiB).
    pub max_zip_uncompressed_bytes: usize,
    /// Maximum entry count in a ZIP archive (default 1,024, hard max 8,192).
    pub max_zip_entries: usize,
    /// Maximum decompressed Kiwi payload in bytes (default and hard max 64 MiB).
    pub max_kiwi_decompressed_bytes: usize,
    /// Maximum Zstd decompression window in bytes (default 8 MiB, hard max 16 MiB).
    pub max_zstd_window_bytes: usize,
    /// Maximum type definitions in a binary Kiwi schema (default 2,048, hard max 8,192).
    pub max_schema_defs: usize,
    /// Maximum decoded `NodeChange` records in a `.fig` message (default 50,000, hard max 100,000).
    pub max_node_changes: usize,
    /// Maximum byte size of a single `.akdesign` or manifest source file (default 4 MiB, hard max 32 MiB).
    pub max_source_bytes: usize,
    /// Maximum AST or scene-tree nesting depth (default 128, hard max 256).
    pub max_ast_depth: usize,
    /// Maximum nodes in a linked document (default 5,000, hard max 100,000).
    pub max_nodes: usize,
    /// Maximum artboards in a document or inspector projection (default 64, hard max 2,048).
    pub max_artboards: usize,
    /// Maximum files walked in a workspace scan (default 256, hard max 4,096).
    pub max_project_files: usize,
    /// Maximum combined non-streamed project file bytes in a workspace scan (default 32 MiB, hard max 256 MiB).
    pub max_project_total_bytes: usize,
    /// Maximum image width or height in pixels (default and hard max 16,384 px).
    pub max_image_edge: u32,
    /// Maximum decoded RGBA image buffer in bytes (default and hard max 128 MiB).
    pub max_image_decoded_bytes: usize,
    /// Maximum expanded component instance occurrences (default 10,000, hard max 200,000).
    pub max_expanded_instances: usize,
    /// Maximum nested component instance depth (default 32, hard max 64).
    pub max_instance_depth: usize,
    /// Maximum rendered surface width or height in pixels (default and hard max 16,384 px).
    pub max_render_edge: u32,
    /// Maximum rendered pixels per image (default and hard max 67,108,864 px; CPU still caps at [`MAX_CPU_RENDER_PIXELS`]).
    pub max_render_pixels: u64,
    /// Peak per-request tracked memory budget in bytes (default and hard max 512 MiB).
    pub max_peak_request_bytes: usize,
    /// Maximum pairwise sibling overlap checks during lint (default 100,000, hard max 500,000).
    pub max_overlap_checks: usize,
    /// Maximum overlap reports emitted during lint (default 500, hard max 2,000).
    pub max_overlap_reports: usize,
    /// Default cell limit for mode/viewport matrix sweeps (default 16, hard max 256).
    pub default_max_matrix: usize,
    /// Maximum JSON-RPC request line size for MCP in bytes (default 256 KiB, hard max 1 MiB).
    pub max_mcp_request_bytes: usize,
    /// Maximum JSON-RPC response size for MCP in bytes (default 4 MiB, hard max 8 MiB).
    pub max_mcp_response_bytes: usize,
    /// Maximum serialized inspector-v1 JSON payload in bytes (default and hard max 1 MiB).
    pub max_inspector_json_bytes: usize,
    /// Maximum layer nesting depth emitted by inspector-v1 projection (default and hard max 16).
    pub max_inspector_depth: usize,
    /// Cap on the whole `.fig` container size; `None` means unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fig_container_bytes: Option<u64>,
    /// Cap on bytes streamed past, never resident, in a render-only import; only the caller can raise it, never a workspace manifest.
    #[serde(default = "default_max_kiwi_scan_bytes")]
    pub max_kiwi_scan_bytes: usize,
    /// Cap on records streamed past, never resident, in a render-only import; only the caller can raise it, never a workspace manifest.
    #[serde(default = "default_max_kiwi_scan_records")]
    pub max_kiwi_scan_records: usize,
}

fn default_max_kiwi_scan_bytes() -> usize {
    MAX_KIWI_SCAN_BYTES
}

fn default_max_kiwi_scan_records() -> usize {
    MAX_KIWI_SCAN_RECORDS
}

impl Default for DesignLimits {
    fn default() -> Self {
        Self {
            max_fig_input_bytes: MAX_FIG_INPUT_BYTES,
            max_zip_uncompressed_bytes: MAX_ZIP_UNCOMPRESSED_BYTES,
            max_zip_entries: MAX_ZIP_ENTRIES,
            max_kiwi_decompressed_bytes: MAX_KIWI_DECOMPRESSED_BYTES,
            max_zstd_window_bytes: MAX_ZSTD_WINDOW_BYTES,
            max_schema_defs: MAX_SCHEMA_DEFS,
            max_node_changes: MAX_NODE_CHANGES,
            max_source_bytes: MAX_SOURCE_BYTES,
            max_ast_depth: MAX_AST_DEPTH,
            max_nodes: MAX_NODES,
            max_artboards: MAX_ARTBOARDS,
            max_project_files: MAX_PROJECT_FILES,
            max_project_total_bytes: MAX_PROJECT_TOTAL_BYTES,
            max_image_edge: MAX_IMAGE_EDGE,
            max_image_decoded_bytes: MAX_IMAGE_DECODED_BYTES,
            max_expanded_instances: MAX_EXPANDED_INSTANCES,
            max_instance_depth: MAX_INSTANCE_DEPTH,
            max_render_edge: MAX_RENDER_EDGE,
            max_render_pixels: MAX_RENDER_PIXELS,
            max_peak_request_bytes: MAX_PEAK_REQUEST_BYTES,
            max_overlap_checks: MAX_OVERLAP_CHECKS,
            max_overlap_reports: MAX_OVERLAP_REPORTS,
            default_max_matrix: DEFAULT_MAX_MATRIX,
            max_mcp_request_bytes: MAX_MCP_REQUEST_BYTES,
            max_mcp_response_bytes: MAX_MCP_RESPONSE_BYTES,
            max_inspector_json_bytes: MAX_INSPECTOR_JSON_BYTES,
            max_inspector_depth: MAX_INSPECTOR_DEPTH,
            max_fig_container_bytes: None,
            max_kiwi_scan_bytes: MAX_KIWI_SCAN_BYTES,
            max_kiwi_scan_records: MAX_KIWI_SCAN_RECORDS,
        }
    }
}

impl DesignLimits {
    /// Preset with raised caps for large `.fig` files and big split projects (up to 100k nodes, 256 MiB scan).
    pub fn large_file() -> Self {
        Self {
            max_fig_input_bytes: 32 * 1024 * 1024,
            max_zip_uncompressed_bytes: 64 * 1024 * 1024,
            max_zip_entries: 4_096,
            max_kiwi_decompressed_bytes: 64 * 1024 * 1024,
            max_zstd_window_bytes: 8 * 1024 * 1024,
            max_schema_defs: 4_096,
            max_node_changes: HARD_MAX_NODE_CHANGES,
            max_source_bytes: 16 * 1024 * 1024,
            max_ast_depth: 256,
            max_nodes: HARD_MAX_NODES,
            max_artboards: 512,
            max_project_files: 2_048,
            max_project_total_bytes: HARD_MAX_PROJECT_TOTAL_BYTES,
            max_image_edge: HARD_MAX_IMAGE_EDGE,
            max_image_decoded_bytes: HARD_MAX_IMAGE_DECODED_BYTES,
            max_expanded_instances: 100_000,
            max_instance_depth: 64,
            max_render_edge: HARD_MAX_RENDER_EDGE,
            max_render_pixels: HARD_MAX_RENDER_PIXELS,
            max_peak_request_bytes: HARD_MAX_PEAK_REQUEST_BYTES,
            max_overlap_checks: 250_000,
            max_overlap_reports: 1_000,
            default_max_matrix: 16,
            max_mcp_request_bytes: 256 * 1024,
            max_mcp_response_bytes: 4 * 1024 * 1024,
            max_inspector_json_bytes: 1024 * 1024,
            max_inspector_depth: 16,
            max_fig_container_bytes: None,
            max_kiwi_scan_bytes: 256 * 1024 * 1024,
            max_kiwi_scan_records: 500_000,
        }
    }

    /// Preset setting every bounded field to its `HARD_MAX_*` ceiling and `max_fig_container_bytes` to `None`.
    pub fn hard_max() -> Self {
        Self {
            max_fig_input_bytes: HARD_MAX_FIG_INPUT_BYTES,
            max_zip_uncompressed_bytes: HARD_MAX_ZIP_UNCOMPRESSED_BYTES,
            max_zip_entries: HARD_MAX_ZIP_ENTRIES,
            max_kiwi_decompressed_bytes: HARD_MAX_KIWI_DECOMPRESSED_BYTES,
            max_zstd_window_bytes: HARD_MAX_ZSTD_WINDOW_BYTES,
            max_schema_defs: HARD_MAX_SCHEMA_DEFS,
            max_node_changes: HARD_MAX_NODE_CHANGES,
            max_source_bytes: HARD_MAX_SOURCE_BYTES,
            max_ast_depth: HARD_MAX_AST_DEPTH,
            max_nodes: HARD_MAX_NODES,
            max_artboards: HARD_MAX_ARTBOARDS,
            max_project_files: HARD_MAX_PROJECT_FILES,
            max_project_total_bytes: HARD_MAX_PROJECT_TOTAL_BYTES,
            max_image_edge: HARD_MAX_IMAGE_EDGE,
            max_image_decoded_bytes: HARD_MAX_IMAGE_DECODED_BYTES,
            max_expanded_instances: HARD_MAX_EXPANDED_INSTANCES,
            max_instance_depth: HARD_MAX_INSTANCE_DEPTH,
            max_render_edge: HARD_MAX_RENDER_EDGE,
            max_render_pixels: HARD_MAX_RENDER_PIXELS,
            max_peak_request_bytes: HARD_MAX_PEAK_REQUEST_BYTES,
            max_overlap_checks: HARD_MAX_OVERLAP_CHECKS,
            max_overlap_reports: HARD_MAX_OVERLAP_REPORTS,
            default_max_matrix: HARD_MAX_DEFAULT_MAX_MATRIX,
            max_mcp_request_bytes: HARD_MAX_MCP_REQUEST_BYTES,
            max_mcp_response_bytes: HARD_MAX_MCP_RESPONSE_BYTES,
            max_inspector_json_bytes: HARD_MAX_INSPECTOR_JSON_BYTES,
            max_inspector_depth: HARD_MAX_INSPECTOR_DEPTH,
            max_fig_container_bytes: None,
            max_kiwi_scan_bytes: HARD_MAX_KIWI_SCAN_BYTES,
            max_kiwi_scan_records: HARD_MAX_KIWI_SCAN_RECORDS,
        }
    }

    /// Clamps every field to `1..=HARD_MAX_*` and bounds scan caps when decode caps are lowered below default.
    pub fn clamped_to_hard_ceilings(self) -> Self {
        Self {
            max_fig_input_bytes: self.max_fig_input_bytes.clamp(1, HARD_MAX_FIG_INPUT_BYTES),
            max_zip_uncompressed_bytes: self
                .max_zip_uncompressed_bytes
                .clamp(1, HARD_MAX_ZIP_UNCOMPRESSED_BYTES),
            max_zip_entries: self.max_zip_entries.clamp(1, HARD_MAX_ZIP_ENTRIES),
            max_kiwi_decompressed_bytes: self
                .max_kiwi_decompressed_bytes
                .clamp(1, HARD_MAX_KIWI_DECOMPRESSED_BYTES),
            max_zstd_window_bytes: self
                .max_zstd_window_bytes
                .clamp(1, HARD_MAX_ZSTD_WINDOW_BYTES),
            max_schema_defs: self.max_schema_defs.clamp(1, HARD_MAX_SCHEMA_DEFS),
            max_node_changes: self.max_node_changes.clamp(1, HARD_MAX_NODE_CHANGES),
            max_source_bytes: self.max_source_bytes.clamp(1, HARD_MAX_SOURCE_BYTES),
            max_ast_depth: self.max_ast_depth.clamp(1, HARD_MAX_AST_DEPTH),
            max_nodes: self.max_nodes.clamp(1, HARD_MAX_NODES),
            max_artboards: self.max_artboards.clamp(1, HARD_MAX_ARTBOARDS),
            max_project_files: self.max_project_files.clamp(1, HARD_MAX_PROJECT_FILES),
            max_project_total_bytes: self
                .max_project_total_bytes
                .clamp(1, HARD_MAX_PROJECT_TOTAL_BYTES),
            max_image_edge: self.max_image_edge.clamp(1, HARD_MAX_IMAGE_EDGE),
            max_image_decoded_bytes: self
                .max_image_decoded_bytes
                .clamp(1, HARD_MAX_IMAGE_DECODED_BYTES),
            max_expanded_instances: self
                .max_expanded_instances
                .clamp(1, HARD_MAX_EXPANDED_INSTANCES),
            max_instance_depth: self.max_instance_depth.clamp(1, HARD_MAX_INSTANCE_DEPTH),
            max_render_edge: self.max_render_edge.clamp(1, HARD_MAX_RENDER_EDGE),
            max_render_pixels: self.max_render_pixels.clamp(1, HARD_MAX_RENDER_PIXELS),
            max_peak_request_bytes: self
                .max_peak_request_bytes
                .clamp(1, HARD_MAX_PEAK_REQUEST_BYTES),
            max_overlap_checks: self.max_overlap_checks.clamp(1, HARD_MAX_OVERLAP_CHECKS),
            max_overlap_reports: self.max_overlap_reports.clamp(1, HARD_MAX_OVERLAP_REPORTS),
            default_max_matrix: self
                .default_max_matrix
                .clamp(1, HARD_MAX_DEFAULT_MAX_MATRIX),
            max_mcp_request_bytes: self
                .max_mcp_request_bytes
                .clamp(1, HARD_MAX_MCP_REQUEST_BYTES),
            max_mcp_response_bytes: self
                .max_mcp_response_bytes
                .clamp(1, HARD_MAX_MCP_RESPONSE_BYTES),
            max_inspector_json_bytes: self
                .max_inspector_json_bytes
                .clamp(1, HARD_MAX_INSPECTOR_JSON_BYTES),
            max_inspector_depth: self.max_inspector_depth.clamp(1, HARD_MAX_INSPECTOR_DEPTH),
            max_fig_container_bytes: clamp_optional_cap(self.max_fig_container_bytes),
            max_kiwi_scan_bytes: self.max_kiwi_scan_bytes,
            max_kiwi_scan_records: self.max_kiwi_scan_records,
        }
        .with_bounded_scan_limits()
    }

    /// Merges caller and optional workspace manifest limits; manifests can only tighten caps unless `allow_manifest_limits` is true and the caller left a field at or above default, and never alter scan caps.
    pub fn resolve_with_manifest(
        caller: &Self,
        allow_manifest_limits: bool,
        manifest: Option<&Self>,
    ) -> Self {
        let def = Self::default();
        let hard = Self::hard_max();
        macro_rules! resolve {
            ($field:ident) => {
                resolve_limit_field(
                    caller.$field,
                    def.$field,
                    hard.$field,
                    1,
                    allow_manifest_limits,
                    manifest.map(|m| m.$field),
                )
            };
        }
        Self {
            max_fig_input_bytes: resolve!(max_fig_input_bytes),
            max_zip_uncompressed_bytes: resolve!(max_zip_uncompressed_bytes),
            max_zip_entries: resolve!(max_zip_entries),
            max_kiwi_decompressed_bytes: resolve!(max_kiwi_decompressed_bytes),
            max_zstd_window_bytes: resolve!(max_zstd_window_bytes),
            max_schema_defs: resolve!(max_schema_defs),
            max_node_changes: resolve!(max_node_changes),
            max_source_bytes: resolve!(max_source_bytes),
            max_ast_depth: resolve!(max_ast_depth),
            max_nodes: resolve!(max_nodes),
            max_artboards: resolve!(max_artboards),
            max_project_files: resolve!(max_project_files),
            max_project_total_bytes: resolve!(max_project_total_bytes),
            max_image_edge: resolve!(max_image_edge),
            max_image_decoded_bytes: resolve!(max_image_decoded_bytes),
            max_expanded_instances: resolve!(max_expanded_instances),
            max_instance_depth: resolve!(max_instance_depth),
            max_render_edge: resolve!(max_render_edge),
            max_render_pixels: resolve!(max_render_pixels),
            max_peak_request_bytes: resolve!(max_peak_request_bytes),
            max_overlap_checks: resolve!(max_overlap_checks),
            max_overlap_reports: resolve!(max_overlap_reports),
            default_max_matrix: resolve!(default_max_matrix),
            max_mcp_request_bytes: resolve!(max_mcp_request_bytes),
            max_mcp_response_bytes: resolve!(max_mcp_response_bytes),
            max_inspector_json_bytes: resolve!(max_inspector_json_bytes),
            max_inspector_depth: resolve!(max_inspector_depth),
            max_fig_container_bytes: resolve_optional_cap(
                caller.max_fig_container_bytes,
                manifest.and_then(|m| m.max_fig_container_bytes),
            ),
            max_kiwi_scan_bytes: caller.max_kiwi_scan_bytes,
            max_kiwi_scan_records: caller.max_kiwi_scan_records,
        }
        .with_bounded_scan_limits()
    }

    /// Clamps the scan caps, then holds each to its decode cap once that one is below its default.
    fn with_bounded_scan_limits(mut self) -> Self {
        self.max_kiwi_scan_bytes = self.max_kiwi_scan_bytes.clamp(1, HARD_MAX_KIWI_SCAN_BYTES);
        self.max_kiwi_scan_records = self
            .max_kiwi_scan_records
            .clamp(1, HARD_MAX_KIWI_SCAN_RECORDS);
        if self.max_kiwi_decompressed_bytes < MAX_KIWI_DECOMPRESSED_BYTES {
            self.max_kiwi_scan_bytes = self
                .max_kiwi_scan_bytes
                .min(self.max_kiwi_decompressed_bytes);
        }
        if self.max_node_changes < MAX_NODE_CHANGES {
            self.max_kiwi_scan_records = self.max_kiwi_scan_records.min(self.max_node_changes);
        }
        self
    }
}

fn resolve_limit_field<T: Ord + Copy>(
    caller: T,
    default: T,
    hard_max: T,
    min_value: T,
    allow_manifest_limits: bool,
    manifest: Option<T>,
) -> T {
    let c = caller.clamp(min_value, hard_max);
    let Some(m_raw) = manifest else {
        return c;
    };
    let m = m_raw.clamp(min_value, hard_max);
    if !allow_manifest_limits || c < default {
        c.min(m)
    } else if c == default {
        m
    } else {
        c.max(m)
    }
}

fn clamp_optional_cap(cap: Option<u64>) -> Option<u64> {
    cap.map(|v| v.max(1))
}

/// `None` is infinity here, so `Ord` on the `Option` itself (`None < Some`) must not be used.
fn resolve_optional_cap(caller: Option<u64>, manifest: Option<u64>) -> Option<u64> {
    match (clamp_optional_cap(caller), clamp_optional_cap(manifest)) {
        (None, m) => m,
        (c, None) => c,
        (Some(c), Some(m)) => Some(c.min(m)),
    }
}

#[derive(Debug)]
struct RequestMemoryBudgetInner {
    current_bytes: AtomicUsize,
    peak_bytes: AtomicUsize,
    windows: window::OpenWindows,
}

impl RequestMemoryBudgetInner {
    /// Call it after `current_bytes` rose to `bytes`.
    fn note_peak(&self, bytes: usize) {
        self.peak_bytes.fetch_max(bytes, Ordering::AcqRel);
        self.windows.note(bytes);
    }

    fn give_back(&self, born: usize, bytes: usize) {
        self.windows.note_release(born, bytes);
        self.current_bytes.fetch_sub(bytes, Ordering::AcqRel);
    }
}

/// The nodes of a document are not charged, nor their copies in the modules of a split project: some 4 KB for each node and copy,
/// which for 90,000 nodes is twice what is charged. The number of nodes has a limit of its own.
///
/// Shared, thread-safe RAII memory budget with a caller-chosen capacity (default `MAX_PEAK_REQUEST_BYTES`, 512 MiB) across
/// assets, Kiwi decode/encode, text shaping, rasterization, and pixel diff within one request.
#[derive(Debug, Clone)]
pub struct RequestMemoryBudget {
    inner: Arc<RequestMemoryBudgetInner>,
    cap_bytes: usize,
}

impl Default for RequestMemoryBudget {
    fn default() -> Self {
        Self::new(MAX_PEAK_REQUEST_BYTES)
    }
}

impl RequestMemoryBudget {
    /// Creates a new budget with `limit_bytes` capacity and zero live/peak usage.
    pub fn new(limit_bytes: usize) -> Self {
        Self {
            inner: Arc::new(RequestMemoryBudgetInner {
                current_bytes: AtomicUsize::new(0),
                peak_bytes: AtomicUsize::new(0),
                windows: window::OpenWindows::default(),
            }),
            cap_bytes: limit_bytes,
        }
    }

    /// Returns a view sharing the same live/peak counters with an effective ceiling of `self.limit_bytes().min(cap)`.
    pub fn with_effective_cap(&self, cap: usize) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            cap_bytes: self.cap_bytes.min(cap),
        }
    }

    /// Configured maximum tracked bytes for this budget handle.
    pub fn limit_bytes(&self) -> usize {
        self.cap_bytes
    }

    /// Currently reserved live bytes across all active reservations on this budget.
    pub fn current_bytes(&self) -> usize {
        self.inner.current_bytes.load(Ordering::Acquire)
    }

    /// High-water mark of reserved bytes observed since creation.
    pub fn peak_bytes(&self) -> usize {
        self.inner.peak_bytes.load(Ordering::Acquire)
    }

    /// Saturating difference `limit_bytes() - current_bytes()`.
    pub fn remaining_bytes(&self) -> usize {
        self.cap_bytes.saturating_sub(self.current_bytes())
    }

    /// Reserves `bytes` against this request budget BEFORE allocation. The returned
    /// [`MemoryReservation`] releases `bytes` automatically when dropped.
    pub fn try_reserve(&self, bytes: usize) -> DesignResult<MemoryReservation> {
        // Read first: a window that opens meanwhile then counts too much rather than too little.
        let born = self.inner.windows.now();
        if bytes == 0 {
            return Ok(MemoryReservation {
                inner: Arc::clone(&self.inner),
                cap_bytes: self.cap_bytes,
                bytes: 0,
                born,
            });
        }
        loop {
            let cur = self.inner.current_bytes.load(Ordering::Acquire);
            let next = cur.checked_add(bytes).ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.cap_bytes as u64,
            })?;
            if next > self.cap_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: next as u64,
                    max: self.cap_bytes as u64,
                });
            }
            if self
                .inner
                .current_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.inner.note_peak(next);
                return Ok(MemoryReservation {
                    inner: Arc::clone(&self.inner),
                    cap_bytes: self.cap_bytes,
                    bytes,
                    born,
                });
            }
        }
    }
}

/// RAII guard for a live allocation tracked by [`RequestMemoryBudget`].
#[derive(Debug)]
pub struct MemoryReservation {
    inner: Arc<RequestMemoryBudgetInner>,
    cap_bytes: usize,
    bytes: usize,
    /// Before which windows it was made.
    born: usize,
}

impl MemoryReservation {
    /// Currently reserved byte count held by this guard.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Adjusts this reservation to `new_bytes`, returning [`DesignError::LimitExceeded`] if growth would exceed the cap.
    pub fn resize(&mut self, new_bytes: usize) -> DesignResult<()> {
        if new_bytes == self.bytes {
            return Ok(());
        }
        if new_bytes < self.bytes {
            let delta = self.bytes - new_bytes;
            self.inner.give_back(self.born, delta);
            self.bytes = new_bytes;
            return Ok(());
        }
        let delta = new_bytes - self.bytes;
        loop {
            let cur = self.inner.current_bytes.load(Ordering::Acquire);
            let next = cur.checked_add(delta).ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.cap_bytes as u64,
            })?;
            if next > self.cap_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: next as u64,
                    max: self.cap_bytes as u64,
                });
            }
            if self
                .inner
                .current_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.inner.note_peak(next);
                self.bytes = new_bytes;
                return Ok(());
            }
        }
    }

    /// Transfers `other`'s reserved bytes into `self`; panics if `other` belongs to a different [`RequestMemoryBudget`].
    pub fn absorb(&mut self, mut other: Self) {
        assert!(
            Arc::ptr_eq(&self.inner, &other.inner),
            "MemoryReservation::absorb requires reservations from the same RequestMemoryBudget"
        );
        self.cap_bytes = self.cap_bytes.min(other.cap_bytes);
        self.born = self.born.min(other.born);
        if other.bytes > 0 {
            self.bytes = self.bytes.saturating_add(other.bytes);
            other.bytes = 0;
        }
    }

    /// Releases the reserved bytes immediately rather than waiting for [`Drop`].
    pub fn release(mut self) {
        if self.bytes > 0 {
            self.inner.give_back(self.born, self.bytes);
            self.bytes = 0;
        }
    }
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.inner.give_back(self.born, self.bytes);
            self.bytes = 0;
        }
    }
}

/// Lock-free RAII handle bundling zero or more [`MemoryReservation`] guards onto IR/output structs.
#[derive(Debug, Clone, Default)]
pub struct ReservationHandle(Vec<Arc<MemoryReservation>>);

impl ReservationHandle {
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    pub fn from_reservation(res: MemoryReservation) -> Self {
        if res.bytes() == 0 {
            Self::empty()
        } else {
            Self(vec![Arc::new(res)])
        }
    }

    pub fn push(&mut self, res: MemoryReservation) {
        if res.bytes() > 0 {
            self.0.push(Arc::new(res));
        }
    }

    pub fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    pub fn reserved_bytes(&self) -> usize {
        self.0
            .iter()
            .map(|res| res.bytes())
            .fold(0usize, usize::saturating_add)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl From<MemoryReservation> for ReservationHandle {
    fn from(res: MemoryReservation) -> Self {
        Self::from_reservation(res)
    }
}

impl PartialEq for ReservationHandle {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for ReservationHandle {}

/// Image container format hints for [`estimate_image_decode_scratch_bytes`] and [`estimate_image_decode_total_bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageDecodeFormat {
    Png,
    Jpeg { progressive: bool },
    WebP { has_alpha: bool },
    Unknown,
}

const PNG_ZLIB_WINDOW_BYTES: usize = 64 * 1024;
const JPEG_PROGRESSIVE_TABLE_SCRATCH_BYTES: usize = 64 * 1024;
const JPEG_BASELINE_TABLE_SCRATCH_BYTES: usize = 32 * 1024;
const WEBP_DECODER_TABLE_SCRATCH_BYTES: usize = 64 * 1024;

/// Conservative internal decoder scratch estimate ONLY (excludes `encoded_len` and final `w*h*4` RGBA output).
pub fn estimate_image_decode_scratch_bytes(
    format: ImageDecodeFormat,
    width: u32,
    height: u32,
    _encoded_len: usize,
) -> Option<usize> {
    if width == 0 || height == 0 {
        return Some(0);
    }
    let w = usize::try_from(width).ok()?;
    let h = usize::try_from(height).ok()?;
    let pixels = w.checked_mul(h)?;
    match format {
        ImageDecodeFormat::Png => {
            let frame_staging = pixels.checked_mul(4)?;
            let filter_scanlines = w.checked_mul(4)?.checked_add(1)?.checked_mul(2)?;
            frame_staging
                .checked_add(PNG_ZLIB_WINDOW_BYTES)?
                .checked_add(filter_scanlines)
        }
        ImageDecodeFormat::Jpeg { progressive: true } => {
            let dct_planes = pixels.checked_mul(8)?;
            let scan_scratch = w
                .checked_mul(16)?
                .checked_mul(4)?
                .checked_add(JPEG_PROGRESSIVE_TABLE_SCRATCH_BYTES)?;
            dct_planes.checked_add(scan_scratch)
        }
        ImageDecodeFormat::Jpeg { progressive: false } => {
            let rgb_buffer = pixels.checked_mul(3)?;
            let row_scratch = w
                .checked_mul(16)?
                .checked_mul(3)?
                .checked_add(JPEG_BASELINE_TABLE_SCRATCH_BYTES)?;
            rgb_buffer.checked_add(row_scratch)
        }
        ImageDecodeFormat::WebP { has_alpha: true } => pixels
            .checked_mul(6)?
            .checked_add(WEBP_DECODER_TABLE_SCRATCH_BYTES),
        ImageDecodeFormat::WebP { has_alpha: false } => pixels
            .checked_mul(4)?
            .checked_add(WEBP_DECODER_TABLE_SCRATCH_BYTES),
        ImageDecodeFormat::Unknown => {
            let worst_planes = pixels.checked_mul(8)?;
            let worst_row = w
                .checked_mul(16)?
                .checked_mul(4)?
                .checked_add(JPEG_PROGRESSIVE_TABLE_SCRATCH_BYTES)?;
            worst_planes.checked_add(worst_row)
        }
    }
}

/// Conservative total image decode memory estimate (`encoded_len` + internal decoder scratch + final `w*h*4` RGBA output).
pub fn estimate_image_decode_total_bytes(
    format: ImageDecodeFormat,
    width: u32,
    height: u32,
    encoded_len: usize,
) -> Option<usize> {
    let w = usize::try_from(width).ok()?;
    let h = usize::try_from(height).ok()?;
    let rgba_output = w.checked_mul(h)?.checked_mul(4)?;
    let scratch = estimate_image_decode_scratch_bytes(format, width, height, encoded_len)?;
    encoded_len.checked_add(scratch)?.checked_add(rgba_output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::ProjectLimitsConfig;

    fn with_cap(cap: Option<u64>) -> DesignLimits {
        DesignLimits {
            max_fig_container_bytes: cap,
            ..DesignLimits::default()
        }
    }

    fn assert_resolved(caller: Option<u64>, manifest: Option<Option<u64>>, expected: Option<u64>) {
        let caller_limits = with_cap(caller);
        let manifest_limits = manifest.map(with_cap);
        for allow in [false, true] {
            let resolved = DesignLimits::resolve_with_manifest(
                &caller_limits,
                allow,
                manifest_limits.as_ref(),
            );
            assert_eq!(
                resolved.max_fig_container_bytes, expected,
                "caller={caller:?} manifest={manifest:?} allow={allow}"
            );
        }
    }

    #[test]
    fn container_cap_is_unlimited_in_every_constructor() {
        assert_eq!(DesignLimits::default().max_fig_container_bytes, None);
        assert_eq!(DesignLimits::large_file().max_fig_container_bytes, None);
        assert_eq!(DesignLimits::hard_max().max_fig_container_bytes, None);
        assert_eq!(MAX_FIG_INPUT_BYTES, 16 * 1024 * 1024);
    }

    #[test]
    fn container_cap_clamp_keeps_none_and_raises_zero() {
        for (cap, expected) in [
            (None, None),
            (Some(0), Some(1)),
            (Some(u64::MAX), Some(u64::MAX)),
        ] {
            let clamped = with_cap(cap).clamped_to_hard_ceilings();
            assert_eq!(clamped.max_fig_container_bytes, expected);
        }
    }

    #[test]
    fn manifest_container_cap_applies_when_caller_is_default() {
        assert_resolved(None, Some(Some(500)), Some(500));
        assert_resolved(None, Some(Some(0)), Some(1));
    }

    #[test]
    fn manifest_never_loosens_explicit_caller_container_cap() {
        assert_resolved(Some(100), Some(Some(500)), Some(100));
        assert_resolved(Some(100), Some(None), Some(100));
    }

    #[test]
    fn tighter_manifest_container_cap_wins() {
        assert_resolved(Some(500), Some(Some(100)), Some(100));
    }

    #[test]
    fn container_cap_without_manifest_value_keeps_caller() {
        assert_resolved(Some(100), None, Some(100));
        assert_resolved(None, None, None);
        assert_resolved(None, Some(None), None);
    }

    #[test]
    fn project_config_validates_container_cap() {
        let config = |cap| ProjectLimitsConfig {
            max_fig_container_bytes: cap,
            ..Default::default()
        };
        for cap in [None, Some(1), Some(u64::MAX)] {
            let limits = config(cap).to_validated_limits().expect("valid cap");
            assert_eq!(limits.max_fig_container_bytes, cap);
        }
        match config(Some(0)).to_validated_limits() {
            Err(DesignError::Validation(message)) => {
                assert_eq!(message, "limits.max_fig_container_bytes must be >= 1");
            }
            other => panic!("expected a validation error, got {other:?}"),
        }
    }

    const LARGE_SCAN: (usize, usize) = (256 * 1024 * 1024, 500_000);
    const DEFAULT_SCAN: (usize, usize) = (64 * 1024 * 1024, 50_000);

    fn scan(limits: DesignLimits) -> (usize, usize) {
        (limits.max_kiwi_scan_bytes, limits.max_kiwi_scan_records)
    }

    #[test]
    fn scan_caps_per_constructor_are_clamp_fixed_points() {
        for (limits, expected) in [
            (DesignLimits::default(), DEFAULT_SCAN),
            (DesignLimits::large_file(), LARGE_SCAN),
            (DesignLimits::hard_max(), LARGE_SCAN),
        ] {
            assert_eq!(scan(limits), expected);
            assert_eq!(scan(limits.clamped_to_hard_ceilings()), expected);
        }
    }

    #[test]
    fn manifest_never_raises_or_directly_lowers_scan_caps() {
        let default = DesignLimits::default();
        let large = DesignLimits::large_file();
        let tiny_scan = DesignLimits {
            max_kiwi_scan_bytes: 1,
            max_kiwi_scan_records: 1,
            ..default
        };
        for allow in [false, true] {
            let resolve = |caller: &DesignLimits, manifest: Option<&DesignLimits>| {
                scan(DesignLimits::resolve_with_manifest(caller, allow, manifest))
            };
            assert_eq!(resolve(&default, Some(&large)), DEFAULT_SCAN);
            assert_eq!(resolve(&default, Some(&tiny_scan)), DEFAULT_SCAN);
            assert_eq!(resolve(&large, None), LARGE_SCAN);
            assert_eq!(resolve(&large, Some(&default)), LARGE_SCAN);
        }
    }

    #[test]
    fn lowered_decode_cap_lowers_only_the_matching_scan_cap() {
        let large = DesignLimits::large_file();
        let low_bytes = DesignLimits {
            max_kiwi_decompressed_bytes: 1_000,
            ..large
        };
        let low_nodes = DesignLimits {
            max_node_changes: 10,
            ..large
        };
        for (lowered, expected) in [
            (low_bytes, (1_000, LARGE_SCAN.1)),
            (low_nodes, (LARGE_SCAN.0, 10)),
        ] {
            let clamped = lowered.clamped_to_hard_ceilings();
            assert_eq!(scan(clamped), expected);
            assert_eq!(clamped.clamped_to_hard_ceilings(), clamped);
            for allow in [false, true] {
                // A manifest does not lower what the caller has raised above the default, as `large_file` does for nodes.
                let from_manifest = if allow && lowered.max_node_changes < large.max_node_changes {
                    LARGE_SCAN
                } else {
                    expected
                };
                for (caller, manifest, expected) in [
                    (&lowered, None, expected),
                    (&lowered, Some(&large), expected),
                    (&large, Some(&lowered), from_manifest),
                ] {
                    let resolved = DesignLimits::resolve_with_manifest(caller, allow, manifest);
                    assert_eq!(scan(resolved), expected, "allow={allow}");
                }
            }
        }
    }

    #[test]
    fn scan_clamp_raises_zero_and_lowers_max() {
        for (value, expected) in [(0, (1, 1)), (usize::MAX, LARGE_SCAN)] {
            let limits = DesignLimits {
                max_kiwi_scan_bytes: value,
                max_kiwi_scan_records: value,
                ..DesignLimits::default()
            };
            assert_eq!(scan(limits.clamped_to_hard_ceilings()), expected);
        }
    }

    #[test]
    fn default_decode_caps_do_not_cap_a_large_scan() {
        let limits = DesignLimits {
            max_kiwi_scan_bytes: LARGE_SCAN.0,
            max_kiwi_scan_records: LARGE_SCAN.1,
            ..DesignLimits::default()
        };
        assert_eq!(scan(limits.clamped_to_hard_ceilings()), LARGE_SCAN);
    }
}
