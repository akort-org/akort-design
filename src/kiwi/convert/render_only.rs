//! Import that serves rendering alone: only the records in scope, no baseline digests and no export data.
use std::ops::Deref;

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, AssetStore};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::import_media::FigImportSource;
use super::import_pass::import_fig_inner;

/// A document nothing can edit, which is why its stored geometry needs no proof against baselines.
///
/// It only lends the document out; the mark in its wire store stops a clone from being exported.
#[derive(Debug)]
pub(crate) struct RenderOnlyDocument(AkDesignDocument);

impl RenderOnlyDocument {
    /// Marks a render-only import that came from compiling `.akdesign` so layout runs through the engine.
    pub(crate) fn mark_compiled_from_akdesign(&mut self) {
        if let Some(preserved) = self.0.preserved.as_mut()
            && let Some(render_only) = preserved.wire_store.render_only.as_mut()
        {
            render_only.mark_compiled_from_akdesign();
        }
    }
}

impl Deref for RenderOnlyDocument {
    type Target = AkDesignDocument;

    fn deref(&self) -> &AkDesignDocument {
        &self.0
    }
}

/// Loads what `scope` draws and depends on; other nodes of the file are absent from the document.
///
/// A target without a place under a page root loads the whole file and is reported as `RenderTargetUnplaced`.
pub(crate) fn import_fig_for_render(
    source: FigImportSource<'_>,
    scope: RenderScope<'_>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(RenderOnlyDocument, AssetStore)> {
    let limits = limits.clamped_to_hard_ceilings();
    let effective_budget = budget.with_effective_cap(limits.max_peak_request_bytes);
    let (doc, assets) = import_fig_inner(source, Some(scope), &effective_budget, &limits)?;
    Ok((RenderOnlyDocument(doc), assets))
}
