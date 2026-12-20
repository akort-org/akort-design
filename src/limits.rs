use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};

pub const MAX_FIG_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ZIP_UNCOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ZIP_ENTRIES: usize = 1_024;
pub const MAX_KIWI_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ZSTD_WINDOW_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SCHEMA_DEFS: usize = 2_048;
pub const MAX_NODE_CHANGES: usize = 50_000;
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_AST_DEPTH: usize = 128;
pub const MAX_NODES: usize = 5_000;
pub const MAX_ARTBOARDS: usize = 64;
pub const MAX_PROJECT_FILES: usize = 256;
pub const MAX_PROJECT_TOTAL_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_IMAGE_EDGE: u32 = 8_192;
pub const MAX_IMAGE_ENCODED_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE_DECODED_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_POLYGON_SIDES: u32 = 1_024;
pub const MAX_EXPANDED_INSTANCES: usize = 10_000;
pub const MAX_INSTANCE_DEPTH: usize = 32;
pub const MAX_RENDER_EDGE: u32 = 4_096;
pub const MAX_RENDER_PIXELS: u64 = 4_194_304;
pub const MAX_PEAK_REQUEST_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_OVERLAP_CHECKS: usize = 100_000;
pub const MAX_OVERLAP_REPORTS: usize = 500;
pub const DEFAULT_MAX_MATRIX: usize = 16;
pub const MAX_MCP_REQUEST_BYTES: usize = 256 * 1024;
pub const MAX_MCP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_INSPECTOR_JSON_BYTES: usize = 1024 * 1024;
pub const MAX_INSPECTOR_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignLimits {
    pub max_fig_input_bytes: usize,
    pub max_zip_uncompressed_bytes: usize,
    pub max_zip_entries: usize,
    pub max_kiwi_decompressed_bytes: usize,
    pub max_zstd_window_bytes: usize,
    pub max_schema_defs: usize,
    pub max_node_changes: usize,
    pub max_source_bytes: usize,
    pub max_ast_depth: usize,
    pub max_nodes: usize,
    pub max_artboards: usize,
    pub max_project_files: usize,
    pub max_project_total_bytes: usize,
    pub max_image_edge: u32,
    pub max_image_decoded_bytes: usize,
    pub max_expanded_instances: usize,
    pub max_instance_depth: usize,
    pub max_render_edge: u32,
    pub max_render_pixels: u64,
    pub max_peak_request_bytes: usize,
    pub max_overlap_checks: usize,
    pub max_overlap_reports: usize,
    pub default_max_matrix: usize,
    pub max_mcp_request_bytes: usize,
    pub max_mcp_response_bytes: usize,
    pub max_inspector_json_bytes: usize,
    pub max_inspector_depth: usize,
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
        }
    }
}

#[derive(Debug)]
struct RequestMemoryBudgetInner {
    limit_bytes: usize,
    current_bytes: AtomicUsize,
    peak_bytes: AtomicUsize,
}

/// Shared, thread-safe RAII memory budget enforcing `MAX_PEAK_REQUEST_BYTES` (64 MiB) across
/// assets, Kiwi decode/encode, text shaping, rasterization, and pixel diff within one request.
#[derive(Debug, Clone)]
pub struct RequestMemoryBudget {
    inner: Arc<RequestMemoryBudgetInner>,
}

impl Default for RequestMemoryBudget {
    fn default() -> Self {
        Self::new(MAX_PEAK_REQUEST_BYTES)
    }
}

impl RequestMemoryBudget {
    pub fn new(limit_bytes: usize) -> Self {
        Self {
            inner: Arc::new(RequestMemoryBudgetInner {
                limit_bytes,
                current_bytes: AtomicUsize::new(0),
                peak_bytes: AtomicUsize::new(0),
            }),
        }
    }

    pub fn limit_bytes(&self) -> usize {
        self.inner.limit_bytes
    }

    pub fn current_bytes(&self) -> usize {
        self.inner.current_bytes.load(Ordering::Acquire)
    }

    pub fn peak_bytes(&self) -> usize {
        self.inner.peak_bytes.load(Ordering::Acquire)
    }

    pub fn remaining_bytes(&self) -> usize {
        self.inner.limit_bytes.saturating_sub(self.current_bytes())
    }

    /// Reserves `bytes` against this request budget BEFORE allocation. The returned
    /// [`MemoryReservation`] releases `bytes` automatically when dropped.
    pub fn try_reserve(&self, bytes: usize) -> DesignResult<MemoryReservation> {
        if bytes == 0 {
            return Ok(MemoryReservation {
                inner: Arc::clone(&self.inner),
                bytes: 0,
            });
        }
        loop {
            let cur = self.inner.current_bytes.load(Ordering::Acquire);
            let next = cur.checked_add(bytes).ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.inner.limit_bytes as u64,
            })?;
            if next > self.inner.limit_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: next as u64,
                    max: self.inner.limit_bytes as u64,
                });
            }
            if self
                .inner
                .current_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.inner.peak_bytes.fetch_max(next, Ordering::AcqRel);
                return Ok(MemoryReservation {
                    inner: Arc::clone(&self.inner),
                    bytes,
                });
            }
        }
    }
}

/// RAII guard for a live allocation tracked by [`RequestMemoryBudget`].
#[derive(Debug)]
pub struct MemoryReservation {
    inner: Arc<RequestMemoryBudgetInner>,
    bytes: usize,
}

impl MemoryReservation {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn resize(&mut self, new_bytes: usize) -> DesignResult<()> {
        if new_bytes == self.bytes {
            return Ok(());
        }
        if new_bytes < self.bytes {
            let delta = self.bytes - new_bytes;
            self.inner.current_bytes.fetch_sub(delta, Ordering::AcqRel);
            self.bytes = new_bytes;
            return Ok(());
        }
        let delta = new_bytes - self.bytes;
        loop {
            let cur = self.inner.current_bytes.load(Ordering::Acquire);
            let next = cur.checked_add(delta).ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.inner.limit_bytes as u64,
            })?;
            if next > self.inner.limit_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: next as u64,
                    max: self.inner.limit_bytes as u64,
                });
            }
            if self
                .inner
                .current_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.inner.peak_bytes.fetch_max(next, Ordering::AcqRel);
                self.bytes = new_bytes;
                return Ok(());
            }
        }
    }

    pub fn release(mut self) {
        if self.bytes > 0 {
            self.inner
                .current_bytes
                .fetch_sub(self.bytes, Ordering::AcqRel);
            self.bytes = 0;
        }
    }
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.inner
                .current_bytes
                .fetch_sub(self.bytes, Ordering::AcqRel);
            self.bytes = 0;
        }
    }
}
