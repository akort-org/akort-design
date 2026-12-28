use crate::assets::png_budget::{enforce_budget_ceiling, read_and_decode_png_budgeted};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, DiffOptions, PixelDiffReport, RenderBackend, ResolvedRenderBackend,
    extend_diagnostics_dedup,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::vcs::{diff_document_subtrees, diff_documents};

use super::{DesignDiffResult, DesignEngine, diff_rgba_normalized};

impl DesignEngine {
    /// Computes a semantic diff between `base_file` and `head_file` (optionally scoped to `node_id`), plus a CPU visual pixel diff when `visual` is `true`.
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `node_id` is missing from both files, [`DesignError::UnsupportedFeature`] for expanded instance occurrences, or load/render/diff errors.
    pub fn diff(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
    ) -> DesignResult<DesignDiffResult> {
        self.diff_with_backend(
            base_file,
            head_file,
            node_id,
            visual,
            opts,
            RenderBackend::Cpu,
        )
    }

    /// Same as [`Self::diff`], selecting `backend` for visual rendering (if `Auto` falls back to CPU on `base_file`, `head_file` also renders on CPU).
    /// # Errors
    /// Returns the same errors as [`Self::diff`], plus [`DesignError::UnsupportedFeature`] or [`DesignError::Render`] for GPU failures.
    pub fn diff_with_backend(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
        backend: RenderBackend,
    ) -> DesignResult<DesignDiffResult> {
        self.diff_with_effective_limits_and_backend(
            base_file, head_file, node_id, visual, opts, backend,
        )
        .map(|(result, _)| result)
    }

    pub(super) fn diff_with_effective_limits(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
    ) -> DesignResult<(DesignDiffResult, DesignLimits)> {
        self.diff_with_effective_limits_and_backend(
            base_file,
            head_file,
            node_id,
            visual,
            opts,
            RenderBackend::Cpu,
        )
    }

    pub(super) fn diff_with_effective_limits_and_backend(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
        backend: RenderBackend,
    ) -> DesignResult<(DesignDiffResult, DesignLimits)> {
        let (base, head, effective_limits, effective_budget) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let base = self.load_doc_and_optional_png_with_peeked(
                base_file,
                node_id,
                visual.then_some(backend),
                &effective_budget,
                &peeked,
            )?;
            let head_render_backend = visual.then(|| {
                if backend == RenderBackend::Auto
                    && base
                        .png
                        .as_ref()
                        .is_some_and(|p| p.backend_used == ResolvedRenderBackend::Cpu)
                {
                    RenderBackend::Cpu
                } else {
                    backend
                }
            });
            let head = self.load_doc_and_optional_png_with_peeked(
                head_file,
                node_id,
                head_render_backend,
                &effective_budget,
                &peeked,
            )?;
            Ok((base, head, peeked.effective_limits, effective_budget))
        })?;
        let semantic = if let Some(raw_node_id) = node_id {
            let resolve = |doc: &AkDesignDocument| {
                self.resolve_diff_subtree_root_with_limits(doc, raw_node_id, &effective_limits)
            };
            let base_root = resolve(&base.doc)?;
            let head_root = resolve(&head.doc)?;
            if base_root.is_none() && head_root.is_none() {
                return Err(DesignError::NotFound(format!(
                    "node `{raw_node_id}` not found in base `{base_file}` or head `{head_file}`"
                )));
            }
            diff_document_subtrees(&base.doc, &head.doc, base_root.as_ref(), head_root.as_ref())
        } else {
            diff_documents(&base.doc, &head.doc)
        };
        let (base_png, head_png) = (base.png, head.png);
        drop((base.doc, head.doc));

        let mut diagnostics = Vec::new();
        let mut backend_used = None;
        let mut backend_used_right = None;
        let visual_report = if let (Some(base_payload), Some(head_payload)) = (base_png, head_png) {
            backend_used = Some(base_payload.backend_used);
            backend_used_right = Some(head_payload.backend_used);
            let (rgba_a, base_diags) = self.decode_rendered_png_with_limits(
                base_payload,
                &effective_limits,
                &effective_budget,
            )?;
            let (rgba_b, head_diags) = self.decode_rendered_png_with_limits(
                head_payload,
                &effective_limits,
                &effective_budget,
            )?;
            extend_diagnostics_dedup(&mut diagnostics, base_diags);
            extend_diagnostics_dedup(&mut diagnostics, head_diags);
            Some(diff_rgba_normalized(
                &rgba_a,
                &rgba_b,
                opts,
                &effective_budget,
            )?)
        } else {
            None
        };

        Ok((
            DesignDiffResult {
                semantic,
                visual: visual_report,
                diagnostics,
                backend_used,
                backend_used_right,
            },
            effective_limits,
        ))
    }

    /// Reads two workspace-relative PNG files under a read lock and compares them using `opts` and `budget`.
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::NotFound`], [`DesignError::Codec`], [`DesignError::InvalidParams`], or [`DesignError::LimitExceeded`].
    pub fn diff_png_files(
        &self,
        png_a_rel: &str,
        png_b_rel: &str,
        opts: DiffOptions,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<PixelDiffReport> {
        enforce_budget_ceiling(budget)?;
        let (rgba_a, rgba_b, effective_budget) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            drop(self.collect_and_verify_workspace_digests(&peeked)?);
            let effective_budget =
                budget.with_effective_cap(peeked.effective_limits.max_peak_request_bytes);
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let rgba_a = read_and_decode_png_budgeted(
                &fs,
                png_a_rel,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            let rgba_b = read_and_decode_png_budgeted(
                &fs,
                png_b_rel,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            Ok((rgba_a, rgba_b, effective_budget))
        })?;
        diff_rgba_normalized(&rgba_a, &rgba_b, opts, &effective_budget)
    }
}
