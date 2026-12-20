pub mod export;
pub mod resolve;

pub use crate::limits::DEFAULT_MAX_MATRIX;
pub use export::{
    TokenExportFormat, export_tokens, export_tokens_with_overlay, tailwind_css_var_name,
};
pub use resolve::{
    MAX_ALIAS_HOPS, ResolvedSharedStyle, VariableCollectionSummary, VariableDefsReport,
    default_max_matrix, effective_modes_for_node, enumerate_mode_matrices, get_variable_defs,
    get_variable_defs_mcp, merge_theme_overlays, merge_theme_overlays_for_doc,
    parse_token_override_value, resolve_document_bindings, resolve_node_value,
    resolve_shared_style, resolve_token_ref, resolve_tokens, resolve_view_bindings,
};
