use std::borrow::Cow;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::enforce_budget_ceiling;
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs as _;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, CompiledFigArtifact, LINK_TARGET_MISSING,
    absent_records, assumed_ratios, check_text_fill_color_conflict, extend_diagnostics_dedup,
    is_file_reference, link_target_missing, missing_link_targets, stored_paint_conflict,
};
use crate::kiwi::convert::{
    compile_fig_with_diagnostics, lost_thumbnails, missing_envelope, moved_components,
    unused_in_slices,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, sha256_hex};
use crate::scene::validate_tree_with_limits;

use super::super::cache::fig_write::{
    CacheLookupStep, FigEncoder, WrittenFig, lookup_cached_fig_step,
};
use super::super::cache::{
    BakeContext, bake_document, build_prepared_render_data, cache_rel_path,
    compute_invalidation_closure, compute_project_cache_key, read_cached_diagnostics,
    view_covers_roots, with_transient_components, write_cached_diagnostics,
};
use super::super::load::apply_effective_theme_to_doc;
use super::super::resolve::ignored_values;
use super::super::{
    CompileFigOptions, CompiledFig, CompiledFigBytes, DesignEngine, scope_cache_key_for_limits,
};
use super::FigCompileTarget;

impl DesignEngine {
    pub(super) fn fig_compile_target(
        &self,
        linked: &LinkedProject,
        opts: &CompileFigOptions<'_>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<FigCompileTarget> {
        enforce_budget_ceiling(budget)?;
        let limits = limits.clamped_to_hard_ceilings();
        let nodes = linked.document.nodes.values();
        for node in nodes.filter(|node| !is_file_reference(node.id.as_str())) {
            check_text_fill_color_conflict(&linked.document, node)
                .map_err(DesignError::Validation)?;
        }
        let base_cache_key =
            compute_project_cache_key(linked, opts.eff_overlay, opts.theme_sha256, opts.viewport)?;
        Ok(FigCompileTarget {
            fs: self.fs_for_limits(&limits)?,
            cache_key: self
                .scope_cache_key_for_fonts(scope_cache_key_for_limits(&base_cache_key, &limits)),
            budget: Self::effective_budget(Some(budget), &limits),
            limits,
        })
    }

    /// A file laid out with fonts from outside must not be taken for one with the built-in fonts.
    fn scope_cache_key_for_fonts(&self, key: String) -> String {
        match self.shaper.font_fingerprint() {
            Some(fonts) => sha256_hex(format!("fonts-v1:{key}:{fonts}").as_bytes()),
            None => key,
        }
    }

    pub(super) fn compile_document_to_fig_artifact(
        &self,
        doc: Cow<'_, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &FigCompileTarget,
    ) -> DesignResult<CompiledFig> {
        self.write_document_as_fig(doc, opts, target, false)?
            .into_kept()
    }

    pub(super) fn write_document_as_fig(
        &self,
        doc: Cow<'_, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &FigCompileTarget,
        may_stay_unkept: bool,
    ) -> DesignResult<WrittenFig> {
        if !opts.persist_cache {
            return Err(DesignError::Internal(
                "a `.fig` artifact is always written to the design cache, but the caller asked for no cache write"
                    .to_owned(),
            ));
        }
        let FigCompileTarget {
            fs,
            cache_key,
            budget,
            ..
        } = target;

        let unusable = match lookup_cached_fig_step(fs, cache_key, budget, may_stay_unkept)? {
            CacheLookupStep::Hit {
                artifact,
                diagnostics,
            } => {
                return Ok(WrittenFig {
                    artifact,
                    diagnostics,
                    unkept: None,
                });
            }
            CacheLookupStep::Miss { unusable } => unusable,
        };
        let _span = crate::perf::span(crate::perf::Stage::FigEncode);
        self.prepare_fig_encoder(doc, opts, target)?
            .write(fs, cache_key, unusable, may_stay_unkept)
    }

    pub(super) fn compile_document_to_fig_bytes(
        &self,
        doc: Cow<'_, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &FigCompileTarget,
    ) -> DesignResult<CompiledFigBytes> {
        let FigCompileTarget {
            fs,
            cache_key,
            limits,
            budget,
        } = target;
        let cache_rel = cache_rel_path(cache_key);
        if fs.exists(&cache_rel)? {
            match self.read_bytes_budgeted_with_limits(
                &cache_rel,
                limits.max_fig_input_bytes,
                limits,
                budget,
            ) {
                Ok((fig_bytes, guard)) => {
                    let diagnostics = read_cached_diagnostics(fs, cache_key, budget)?;
                    let artifact = CompiledFigArtifact {
                        path: cache_rel,
                        sha256: sha256_hex(&fig_bytes),
                        bytes_len: fig_bytes.len(),
                        cache_hit: true,
                    };
                    return Ok(CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                        diagnostics,
                    });
                }
                Err(DesignError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }

        let _span = crate::perf::span(crate::perf::Stage::FigEncode);
        let FigEncoder {
            doc,
            assets,
            prepared,
            mut diagnostics,
            ..
        } = self.prepare_fig_encoder(doc, opts, target)?;
        let (fig_bytes, export_diagnostics) = compile_fig_with_diagnostics(
            doc.as_ref(),
            assets.as_asset_store(),
            prepared.as_ref(),
            budget,
            limits,
        )?;
        extend_diagnostics_dedup(&mut diagnostics, export_diagnostics);
        drop((prepared, assets, doc));

        if fig_bytes.len() > limits.max_fig_input_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_FIG_INPUT_BYTES",
                actual: fig_bytes.len() as u64,
                max: limits.max_fig_input_bytes as u64,
            });
        }

        let path = if opts.persist_cache {
            write_cached_diagnostics(fs, cache_key, &diagnostics)?;
            fs.write_atomic(&cache_rel, &fig_bytes)?;
            cache_rel
        } else {
            String::new()
        };
        let artifact = CompiledFigArtifact {
            path,
            sha256: sha256_hex(&fig_bytes),
            bytes_len: fig_bytes.len(),
            cache_hit: false,
        };
        let guard = budget.try_reserve(fig_bytes.len())?;
        Ok(CompiledFigBytes {
            artifact,
            fig_bytes,
            guard,
            diagnostics,
        })
    }

    /// Lays out, themes, bakes and shapes `doc`; keeps only what the encoder reads.
    fn prepare_fig_encoder<'a>(
        &self,
        doc: Cow<'a, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &'a FigCompileTarget,
    ) -> DesignResult<FigEncoder<'a>> {
        let FigCompileTarget {
            fs, limits, budget, ..
        } = target;
        validate_tree_with_limits(&doc, limits)?;
        let invalidation = compute_invalidation_closure(&doc, opts.eff_overlay, opts.viewport);
        let assets = WorkspaceAssetStore::open_referenced_lazy(fs, &doc, limits, budget)?;
        let is_clean_preserved = invalidation.is_clean_roundtrip && doc.preserved.is_some();
        let (source_doc, transient_roots) = if is_clean_preserved {
            (Cow::Borrowed(&*doc), Vec::new())
        } else {
            with_transient_components(&doc, &invalidation)
        };
        let precomputed = opts
            .precomputed_resolved
            .filter(|view| view_covers_roots(view, &transient_roots));
        let owned_resolved = if is_clean_preserved || precomputed.is_some() {
            None
        } else {
            Some(self.resolve_linked_view_with_limits(
                &source_doc,
                opts.eff_overlay,
                opts.viewport,
                limits,
            )?)
        };
        let resolved_ref = if is_clean_preserved {
            None
        } else {
            precomputed.or(owned_resolved.as_ref())
        };

        let has_active_overrides = opts
            .eff_overlay
            .is_some_and(|ov| !ov.active_modes.is_empty() || !ov.token_overrides.is_empty());
        let mut doc_to_compile: Cow<'_, AkDesignDocument> = if !invalidation.is_clean_roundtrip
            && has_active_overrides
            && let Some(resolved) = resolved_ref
            && let Some(active_overlay) = opts.eff_overlay
        {
            let mut cloned = source_doc.as_ref().clone();
            apply_effective_theme_to_doc(&mut cloned, active_overlay, resolved);
            Cow::Owned(cloned)
        } else {
            Cow::Borrowed(source_doc.as_ref())
        };

        let mut diagnostics = self.shaper.font_diagnostics().to_vec();
        let missing = missing_link_targets(&doc).into_iter();
        diagnostics.extend(missing.map(|(target, node)| CapabilityDiagnostic {
            code: LINK_TARGET_MISSING.to_owned(),
            node_id: Some(node.as_str().to_owned()),
            message: link_target_missing(target),
        }));
        diagnostics.extend(missing_envelope(&doc));
        diagnostics.extend(absent_records(&doc));
        diagnostics.extend(lost_thumbnails(
            &doc,
            assets.as_asset_store(),
            budget,
            limits,
        )?);
        diagnostics.extend(moved_components(&doc, budget, limits)?);
        diagnostics.extend(unused_in_slices(&doc));
        let texts = doc.nodes.values();
        diagnostics.extend(texts.filter_map(|node| stored_paint_conflict(&doc, node)));
        diagnostics.extend(assumed_ratios(&doc));
        let texts = doc.nodes.values().filter(|node| {
            let text = node.text.as_ref();
            text.is_some_and(|text| text.hanging_punctuation)
        });
        diagnostics.extend(texts.map(|node| CapabilityDiagnostic {
            code: "HangingPunctuationNotLaidOut".to_owned(),
            node_id: Some(node.id.as_str().to_owned()),
            message: "hanging punctuation is kept, but a text that is laid out again keeps its marks inside the box".to_owned(),
        }));
        let mut prepared = None;
        if let Some(resolved) = resolved_ref {
            let ctx = BakeContext {
                source: source_doc.as_ref(),
                resolved,
                invalidation: &invalidation,
                overlay: opts.eff_overlay,
            };
            let mut bake_diagnostics = Vec::new();
            bake_document(&mut doc_to_compile, &ctx, &mut bake_diagnostics)?;
            prepared = build_prepared_render_data(
                doc_to_compile.as_ref(),
                resolved,
                &invalidation,
                &self.shaper,
                budget,
            )?;
            extend_diagnostics_dedup(&mut diagnostics, resolved.diagnostics.clone());
            if let Some(prep) = prepared.as_ref() {
                extend_diagnostics_dedup(&mut diagnostics, prep.diagnostics.clone());
            }
            extend_diagnostics_dedup(&mut diagnostics, bake_diagnostics);
        } else {
            extend_diagnostics_dedup(
                &mut diagnostics,
                ignored_values(&doc, opts.eff_overlay, limits),
            );
        }

        let rebuilt =
            into_owned_document(doc_to_compile).or_else(|| into_owned_document(source_doc));
        Ok(FigEncoder {
            doc: rebuilt.map_or(doc, Cow::Owned),
            assets,
            prepared,
            diagnostics,
            budget,
            limits,
        })
    }
}

/// Keeps the linked document only; the parsed modules hold a second copy of every node.
pub(super) fn into_document(linked: LinkedProject) -> Cow<'static, AkDesignDocument> {
    Cow::Owned(linked.document)
}

fn into_owned_document(doc: Cow<'_, AkDesignDocument>) -> Option<AkDesignDocument> {
    match doc {
        Cow::Owned(doc) => Some(doc),
        Cow::Borrowed(_) => None,
    }
}
