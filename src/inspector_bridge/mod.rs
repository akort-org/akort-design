//! Inspector v1 JSON projection and schema validation.
//!
//! Projects an [`crate::ir::AkDesignDocument`] and its computed layout or
//! [`crate::ir::ResolvedView`] into the bounded inspector v1 JSON payload via
//! [`project_to_inspector_v1`] and [`project_resolved_to_inspector_v1`], configured by
//! [`ProjectionOptions`] and validated by [`validate_inspector_v1_json`]. Enforces
//! [`crate::limits::MAX_ARTBOARDS`], [`crate::limits::MAX_NODES`],
//! [`crate::limits::MAX_INSPECTOR_DEPTH`], and [`crate::limits::MAX_INSPECTOR_JSON_BYTES`],
//! returning [`crate::error::DesignError::Validation`] if no projectable artboards exist or
//! [`crate::error::DesignError::LimitExceeded`] when output exceeds the JSON byte cap.

pub mod project_v1;

pub use project_v1::*;
