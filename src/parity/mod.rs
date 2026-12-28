//! Visual parity test manifest loading and suite execution.
//!
//! Loads parity manifests from `akdesign.toml` or legacy `.parity.toml` via
//! [`load_parity_manifest`] and executes targets through [`ParityRunner`], [`run_parity`],
//! and [`run_parity_from_path`] against any [`crate::traits::RenderAndCompare`] backend.
//! Compares rendered PNGs against reference PNGs via [`compare_png_bytes_with_budget`],
//! sharing preloaded sessions across compatible targets and failing with
//! [`crate::error::DesignError::InvalidParams`], [`crate::error::DesignError::Validation`],
//! or [`crate::error::DesignError::LimitExceeded`] on invalid manifests or oversized PNGs.

pub mod manifest;
mod report;
pub mod runner;
mod session;

pub use manifest::{
    AKDESIGN_MANIFEST_FILE, DEFAULT_LEGACY_PARITY_PATH, LEGACY_MIN_CAPTURE_DIM,
    LoadedParityManifest, PARITY_MANIFEST_FILE, ParityManifestSource, SSIM_CHECK_DISABLED,
    load_parity_manifest, parse_parity_manifest_str, parse_size_spec, validate_parity_manifest,
    validate_parity_target, validate_workspace_rel_path,
};
pub use runner::{
    OpenPencilConfig, ParityEngine, ParityRunOptions, ParityRunner, ParitySuiteReport,
    ParityTargetResult, compare_png_bytes, compare_png_bytes_with_budget, decode_png_to_rgba,
    parse_png_dimensions, run_parity, run_parity_from_path, validate_png_stream,
};
pub(crate) use session::targets_share_session;
