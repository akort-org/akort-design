//! Import that serves rendering alone: no baseline digests and no compressed copy of the wire message.
use std::ops::Deref;

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, AssetStore};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::import_media::FigImportSource;
use super::import_pass::{ImportPurpose, import_fig_inner};

/// A document nothing can edit, which is why its stored geometry needs no proof against baselines.
///
/// It only lends the document out; the mark in its wire store stops a clone from being exported.
#[derive(Debug)]
pub(crate) struct RenderOnlyDocument(AkDesignDocument);

impl Deref for RenderOnlyDocument {
    type Target = AkDesignDocument;

    fn deref(&self) -> &AkDesignDocument {
        &self.0
    }
}

/// The scope names what will be drawn; everything still loads until lane p0-b4 forwards it to `import_fig_inner`.
pub(crate) fn import_fig_for_render(
    source: FigImportSource<'_>,
    _scope: RenderScope<'_>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(RenderOnlyDocument, AssetStore)> {
    let limits = limits.clamped_to_hard_ceilings();
    let effective_budget = budget.with_effective_cap(limits.max_peak_request_bytes);
    let purpose = ImportPurpose::RenderOnly;
    let (doc, assets) = import_fig_inner(source, &effective_budget, &limits, purpose)?;
    Ok((RenderOnlyDocument(doc), assets))
}
