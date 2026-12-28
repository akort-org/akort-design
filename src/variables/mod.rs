//! Design token resolution, theme overlays, mode matrix enumeration, and token export.
//!
//! Resolves variable collections, alias chains (up to [`MAX_ALIAS_HOPS`] = 64 hops), pinned
//! node modes, and [`crate::ir::ThemeOverlay`] overrides via [`resolve_tokens`],
//! [`resolve_view_bindings`], and [`merge_theme_overlays_for_doc`]. Enumerates mode
//! combinations via [`enumerate_mode_matrices`] (capped by [`DEFAULT_MAX_MATRIX`] or caller
//! limit) and exports tokens to CSS, Tailwind, DTCG JSON, or Figma JSON via [`export_tokens`]
//! and [`export_tokens_with_overlay`]. Alias cycles or unknown modes fail with
//! [`crate::error::DesignError::Validation`]; oversized matrices fail with
//! [`crate::error::DesignError::LimitExceeded`].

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
