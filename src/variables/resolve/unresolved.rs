//! Variable and style ids that an imported file still references after their definition was removed.
//!
//! Figma keeps the last resolved value next to such an id, so the view keeps that value and reports the id.

use std::collections::BTreeSet;

use crate::ir::{AkDesignDocument, CapabilityDiagnostic, Paint, PaintKind};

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
        let Some(id) = token_guid(raw_ref) else {
            return false;
        };
        if doc
            .collections
            .values()
            .any(|col| col.variables.contains_key(id))
        {
            return false;
        }
        self.tokens.record(id);
        true
    }

    /// Records `style_ref`, which the caller did not find, and returns `true` when it is a GUID.
    pub(super) fn record_missing_style(&mut self, style_ref: &str) -> bool {
        let is_guid = is_guid_ref(style_ref);
        if is_guid {
            self.styles.record(style_ref);
        }
        is_guid
    }

    /// Whether `paint` is a solid whose recorded token left its stored colour and opacity in place.
    pub(super) fn keeps_stored_paint(&self, paint: &Paint) -> bool {
        matches!(
            &paint.kind,
            PaintKind::Solid { token_ref: Some(raw_ref), .. }
                if token_guid(raw_ref).is_some_and(|id| self.tokens.ids.contains(id))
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

/// The GUID in a token reference, without its optional `$` or `@` sigil.
fn token_guid(raw_ref: &str) -> Option<&str> {
    let trimmed = raw_ref.trim();
    let id = trimmed
        .strip_prefix(['$', '@'])
        .unwrap_or(trimmed)
        .trim_start();
    is_guid_ref(id).then_some(id)
}

/// Whether `raw` is exactly `session:local` with two decimal `u32` parts, as `WireGuid` prints it.
fn is_guid_ref(raw: &str) -> bool {
    // `u32::from_str` alone would also accept a leading `+`.
    let is_part =
        |part: &str| part.bytes().all(|b| b.is_ascii_digit()) && part.parse::<u32>().is_ok();
    raw.split_once(':')
        .is_some_and(|(session, local)| is_part(session) && is_part(local))
}

#[cfg(test)]
mod tests {
    use super::{is_guid_ref, token_guid};

    #[test]
    fn only_numeric_session_local_pairs_are_guids() {
        for guid in ["1:2", "0:0", "4294967295:4294967295"] {
            assert!(is_guid_ref(guid), "`{guid}`");
        }
        for other in [
            "",
            ":",
            "1:",
            ":2",
            "1:2:3",
            "+1:2",
            "-1:2",
            "1.2",
            "a:2",
            "1:b",
            " 1:2",
            "4294967296:1",
            "VariableID:1:2",
            "color.brand",
        ] {
            assert!(!is_guid_ref(other), "`{other}`");
        }
        assert_eq!(token_guid("$1:2"), Some("1:2"));
        assert_eq!(token_guid(" @1:2 "), Some("1:2"));
        assert_eq!(token_guid("$color.brand"), None);
        assert_eq!(token_guid("$$1:2"), None);
    }
}
