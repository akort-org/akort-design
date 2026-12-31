//! Auto-layout, stored-geometry resolution, and 2D world transform calculation.
//!
//! Implements [`TaffyLayoutEngine`] for flexbox/grid auto-layout, [`resolve_stored`] for
//! non-auto-layout stored frames, and 2D transform/bounds math in [`bounds`]
//! ([`compute_world_transforms`], [`compute_render_bounds`], [`apply_constraints`]).
//! Coordinates and sizes are in logical design pixels (`f32`). Missing pages fail with
//! [`crate::error::DesignError::NotFound`] and Taffy failures surface as
//! [`crate::error::DesignError::Layout`].

pub mod bounds;
pub mod stored;
pub mod taffy_adapter;

pub use bounds::{
    apply_constraints, build_local_transform2d, compose_transform2d, compute_render_bounds,
    compute_transformed_render_bounds, invert_transform2d, layout_border_weights,
    resolve_node_world_transform, rotated_aabb, transform_point_2d, transformed_rect_aabb,
};
pub(crate) use bounds::{
    box_turn, check_stated_matrix, is_stated_matrix, normalize_angle_deg, to_transform2d, turn_of,
};
pub use stored::{StoredLayout, resolve_stored};
pub use taffy_adapter::{
    ResolvedOccurrence, TaffyLayoutEngine, compute_world_transforms, materialize_node_bindings,
    resolve_occurrence, resolve_root_occurrence,
};
pub(crate) use taffy_adapter::{
    allow_style_slot, binding_fallback_keys, is_resized, layout_may_resize, matching_overrides,
    operands_scale, resolve_occurrence_node, scale_operand, unresized_size,
};
