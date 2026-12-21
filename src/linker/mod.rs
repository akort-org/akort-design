pub mod graph;
pub mod link;
pub mod manifest;

pub use graph::{
    LoadedModule, ProjectGraph, classify_module_path, load_project_graph,
    load_project_graph_with_budget, load_project_graph_with_limits, validate_folder_dag_edge,
    validate_module_contents, validate_rel_module_path,
};
pub(crate) use link::strip_collection_prefix;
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
