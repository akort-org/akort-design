//! Workspace asset storage, verification, hashing, and document validation.
//!
//! Manages workspace-scoped raster assets in [`WorkspaceAssetStore`], budgeted PNG
//! decoding ([`decode_png_rgba_budgeted`], [`read_and_decode_png_budgeted`]), image
//! integrity checks ([`verify_image_bytes`], [`verify_image_bytes_with_budget`]), and
//! strict or lossless project/document validation ([`validate_document`],
//! [`validate_project_strict`], [`check_project_strict`]). Decoded image buffers are
//! bounded by [`crate::limits::DesignLimits::max_image_edge`],
//! [`crate::limits::DesignLimits::max_image_decoded_bytes`], and the active
//! [`crate::limits::RequestMemoryBudget`], failing with
//! [`crate::error::DesignError::LimitExceeded`] or [`crate::error::DesignError::Validation`].

pub mod png_budget;
pub(crate) mod reduce;
pub(crate) mod sha1;
pub mod store;
pub mod validate;

pub use png_budget::{
    decode_png_rgba_budgeted, decode_png_rgba_budgeted_precharged, enforce_budget_ceiling,
    png_decoder_limits, read_and_decode_png_budgeted, read_bytes_budgeted, validate_png_stream,
};

pub use sha1::figma_image_name;
pub use store::{
    AssetInventory, AssetReference, MalformedAssetEntry, RECOMMENDED_MAX_IMAGE_DECODED_BYTES,
    WorkspaceAssetStore, canonical_assets_digest, collect_asset_references,
    collect_referenced_asset_hashes, find_orphan_assets, find_orphan_assets_in_store,
    inspect_asset_inventory, normalize_asset_hash, strict_asset_limits, verify_image_bytes,
    verify_image_bytes_with_budget,
};
pub use validate::{
    AssetValidationResult, ValidationMode, check_document, check_project_strict,
    is_placeholder_name, is_valid_kebab_filename, is_valid_pascal_case, validate_document,
    validate_filename, validate_module_filenames, validate_project_assets,
    validate_project_assets_with_budget, validate_project_strict,
};
