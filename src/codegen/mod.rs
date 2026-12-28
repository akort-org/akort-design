//! UI code generation and Code Connect mapping helpers.
//!
//! Emits target framework snippets and structured design context via [`get_design_context`]
//! and [`get_design_context_mcp`] for [`TargetFramework`] targets (`Gpui`, `ReactTailwind`,
//! `SwiftUi`, `KotlinCompose`), selected by [`select_framework`]. Also collects and validates
//! Code Connect entries via [`get_code_connect_map`], [`collect_subtree_code_connect`], and
//! [`validate_code_connect_entry`]. Missing target nodes fail with
//! [`crate::error::DesignError::NotFound`].

pub mod code_connect;
pub mod emitters;

pub use code_connect::{
    collect_subtree_code_connect, get_code_connect_map, get_code_connect_map_mcp,
    validate_code_connect_entry, validate_code_connect_source,
};
pub use emitters::{
    DesignContextOutput, TargetFramework, get_design_context, get_design_context_mcp,
    select_framework,
};
