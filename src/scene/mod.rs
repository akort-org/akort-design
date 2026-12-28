//! Scene-graph validation, component instance expansion, fractional order keys, and metadata XML.
//!
//! Expands component instances and overrides via [`expand_scene_with_limits`] and
//! [`expand_subtree_with_limits`], validates tree structure and depth via
//! [`validate_tree_with_limits`], manages lexicographic fractional order keys
//! ([`order_key_first`], [`order_key_between`], [`generate_order_keys`]), and emits sparse
//! MCP metadata XML via [`emit_metadata_xml_with_limits`]. Enforces
//! [`crate::limits::DesignLimits::max_ast_depth`], `max_expanded_instances`, and
//! `max_instance_depth`, returning [`crate::error::DesignError::LimitExceeded`] or
//! [`crate::error::DesignError::Validation`] on cycles or cap breaches.

pub mod metadata_xml;
pub mod tree;

pub use metadata_xml::{emit_metadata_xml, emit_metadata_xml_with_limits};
pub(crate) use tree::with_component_properties;
pub use tree::{
    ORDER_KEY_MAX, ORDER_KEY_MIN, ancestors, disambiguate_source_id, expand_scene,
    expand_scene_with_limits, expand_subtree, expand_subtree_with_limits, find_nodes,
    generate_order_keys, is_valid_order_key, mint_wire_guid, order_key_between, order_key_first,
    slugify_source_id, subtree_ids, validate_tree, validate_tree_with_limits,
};
