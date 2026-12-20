//! Workspace asset storage, verification, hashing, and document validation.

pub mod store;
pub mod validate;

pub use store::{
    RECOMMENDED_MAX_IMAGE_DECODED_BYTES, WorkspaceAssetStore, canonical_assets_digest,
    collect_referenced_asset_hashes, find_orphan_assets, find_orphan_assets_in_store,
    normalize_asset_hash, strict_asset_limits, verify_image_bytes,
};
pub use validate::{
    AssetValidationResult, ValidationMode, check_document, is_placeholder_name,
    is_valid_kebab_filename, is_valid_pascal_case, validate_document, validate_filename,
    validate_project_assets,
};
