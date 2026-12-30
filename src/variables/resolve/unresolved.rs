//! Variable and style ids that an imported file still references after their definition was removed.
//!
//! Figma keeps the last resolved value next to such an id, so the view keeps that value and reports the id.

use std::collections::BTreeSet;

use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, Paint, PaintKind, absent_style, absent_token, file_id,
    split_ref,
};

const MAX_SAMPLE_REFS: usize = 5;

#[derive(Debug, Default)]
struct RefTally {
    count: usize,
    ids: BTreeSet<String>,
}

impl RefTally {
    fn record(&mut self, id: &str) {
        self.count += 1;
        if !self.ids.contains(id) {
            self.ids.insert(id.to_owned());
        }
    }

    fn diagnostic(&self, code: &str, kind: &str) -> Option<CapabilityDiagnostic> {
        if self.count == 0 {
            return None;
        }
        let samples: Vec<&str> = self
            .ids
            .iter()
            .take(MAX_SAMPLE_REFS)
            .map(String::as_str)
            .collect();
        Some(CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: None,
            message: format!(
                "{} reference(s) to {} {kind} id(s) missing from the document keep their stored value, e.g. {}",
                self.count,
                self.ids.len(),
                samples.join(", ")
            ),
        })
    }
}

/// Dangling ids met while resolving one view. Resolution without a collector stays strict.
#[derive(Debug, Default)]
pub(in crate::variables) struct UnresolvedRefs {
    tokens: RefTally,
    styles: RefTally,
}

impl UnresolvedRefs {
    /// Records `raw_ref` and returns `true` when it is a GUID that names no variable of `doc`.
    pub(super) fn record_token(&mut self, doc: &AkDesignDocument, raw_ref: &str) -> bool {
        let base = split_ref(raw_ref).map(|(base, _)| base);
        let Some(id) = base.ok().and_then(|base| absent_token(doc, base)) else {
            return false;
        };
        self.tokens.record(id);
        true
    }

    /// Records `style_ref` and returns `true` when it is a GUID that names no style of `doc`.
    pub(super) fn record_style(&mut self, doc: &AkDesignDocument, style_ref: &str) -> bool {
        let absent = absent_style(doc, style_ref);
        absent.inspect(|id| self.styles.record(id)).is_some()
    }

    /// Whether `paint` is a solid whose recorded token left its stored colour and opacity in place.
    pub(super) fn keeps_stored_paint(&self, paint: &Paint) -> bool {
        matches!(
            &paint.kind,
            PaintKind::Solid { token_ref: Some(raw_ref), .. }
                if split_ref(raw_ref)
                    .ok()
                    .and_then(|(base, _)| file_id(base))
                    .is_some_and(|id| self.tokens.ids.contains(id))
        )
    }

    /// At most one diagnostic per code.
    pub(super) fn diagnostics(&self) -> impl Iterator<Item = CapabilityDiagnostic> {
        [
            self.tokens
                .diagnostic("UnresolvedVariableBinding", "variable"),
            self.styles.diagnostic("UnresolvedStyleReference", "style"),
        ]
        .into_iter()
        .flatten()
    }
}
