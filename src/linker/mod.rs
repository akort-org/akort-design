//! Workspace manifest loading, module DAG discovery, project linking, and build cache keys.
//!
//! Parses `akdesign.toml` ([`MANIFEST_FILE`]) via [`parse_manifest_toml`] and
//! [`load_manifest_or_fallback`], discovers and validates the `.akd` module DAG via
//! [`load_project_graph_with_limits`], merges modules into a single [`LinkedProject`] via
//! [`link_project_with_limits`], loads `.fig` preservation sidecars
//! ([`load_preservation_sidecar_with_budget_and_limits`]), and computes cache keys
//! ([`compute_build_cache_key`]). Rejects cyclic or disallowed folder imports with
//! [`crate::error::DesignError::Link`] and enforces [`crate::limits::DesignLimits`].

pub mod graph;
pub mod link;
pub mod manifest;
pub(crate) mod scope;

pub use graph::{
    LoadedModule, ProjectGraph, classify_module_path, load_project_graph,
    load_project_graph_with_budget, load_project_graph_with_limits, validate_folder_dag_edge,
    validate_module_contents, validate_rel_module_path,
};
pub(crate) use link::{
    AliasTables, alias_tables, empty_slot_anchors, resolve_style_ref, resolve_token_ref,
    strip_collection_prefix,
};
pub use link::{
    BuildCacheKeyInput, LinkedProject, build_cache_key_for_project, compute_build_cache_key,
    link_project, link_project_with_limits,
};
pub use manifest::{
    LoadedManifest, MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, PeekedManifestSnapshot,
    estimate_sidecar_json_parse_peak_bytes, load_manifest_or_fallback, load_preservation_sidecar,
    load_preservation_sidecar_with_budget, load_preservation_sidecar_with_budget_and_limits,
    parse_manifest_toml, sha256_hex, single_file_sidecar_path,
};
