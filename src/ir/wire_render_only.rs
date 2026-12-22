//! Marks a wire store that was imported only to render and must never be exported, saved or merged.
use std::fmt;
use std::sync::Arc;

use serde::Serializer;

use crate::error::{DesignError, DesignResult};
use crate::ir::CompactWireStore;

const REFUSAL: &str =
    "this document was imported for rendering only and cannot be exported, saved or merged";

/// The uncompressed Kiwi message of a render-only import; only this crate can create one.
#[derive(Clone, PartialEq, Eq)]
pub struct RenderOnlyMessage(Arc<Vec<u8>>);

impl RenderOnlyMessage {
    pub(crate) fn new(message: Vec<u8>) -> Self {
        Self(Arc::new(message))
    }

    pub(crate) fn share(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.0)
    }
}

impl fmt::Debug for RenderOnlyMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RenderOnlyMessage({} bytes)", self.0.len())
    }
}

pub(super) fn refuse_to_serialize<S: Serializer>(
    _: &Option<RenderOnlyMessage>,
    _: S,
) -> Result<S::Ok, S::Error> {
    Err(serde::ser::Error::custom(REFUSAL))
}

impl CompactWireStore {
    pub(crate) fn is_render_only(&self) -> bool {
        self.render_only.is_some()
    }

    /// Every path that exports, saves or merges a document goes through this check.
    pub(crate) fn require_exportable(&self) -> DesignResult<()> {
        if self.is_render_only() {
            return Err(DesignError::UnsupportedFeature(REFUSAL.to_owned()));
        }
        Ok(())
    }
}
