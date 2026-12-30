//! What `check` refuses about ids and a render or a build takes: one diagnostic per file and kind.

use crate::ir::{
    CapabilityDiagnostic, NodeId, ParsedModule, SOURCE_ID_PATTERN, is_file_reference,
    is_valid_source_id,
};
use crate::linker::ProjectGraph;

/// Places that a diagnostic names; the rest are only counted.
const MAX_SAMPLES: usize = 3;

/// Reports the ids that strict `check` refuses, except the ids of a `.fig` file in what was imported from one.
pub(super) fn id_diagnostics(graph: &ProjectGraph) -> Vec<CapabilityDiagnostic> {
    let rules = &graph.manifest.manifest.rules;
    let preserved = graph.preservation.is_some();
    let mut found = Vec::new();
    for (file, module) in &graph.modules {
        let parsed = &module.parsed;
        let keeps_file_ids = parsed.keeps_file_ids(preserved, rules);
        found.extend(missing_ids(file, parsed));
        found.extend(invalid_ids(file, parsed, keeps_file_ids));
    }
    found
}

fn missing_ids(file: &str, parsed: &ParsedModule) -> Option<CapabilityDiagnostic> {
    let places = Places::of(parsed, parsed.made_ids.iter())?;
    Some(places.diagnostic("IdMissing", |count, samples| {
        format!(
            "{count} page(s) or layer(s) in `{file}` have no `id` and get one from their name, so a new name makes another layer in the .fig file: {samples}; `check` refuses them, and `fmt --assign-ids` writes them into the text"
        )
    }))
}

fn invalid_ids(
    file: &str,
    parsed: &ParsedModule,
    keeps_file_ids: bool,
) -> Option<CapabilityDiagnostic> {
    // The parser records a span for every page and layer that the text states.
    let refused = parsed.spans.keys().filter(|id| {
        let id = id.as_str();
        !is_valid_source_id(id) && !(keeps_file_ids && is_file_reference(id))
    });
    let places = Places::of(parsed, refused)?;
    Some(places.diagnostic("IdInvalid", |count, samples| {
        format!(
            "{count} id(s) in `{file}` are not dot-kebab-case: {samples}; `check` refuses them, so rename them to match `{SOURCE_ID_PATTERN}`"
        )
    }))
}

/// Ids of one file, each with its line and column, in the order of the text.
struct Places<'a>(Vec<((u32, u32), &'a NodeId)>);

impl<'a> Places<'a> {
    /// `None` without any id.
    fn of(parsed: &ParsedModule, ids: impl Iterator<Item = &'a NodeId>) -> Option<Self> {
        let position = |id| parsed.spans.get(id).and_then(|span| span.position());
        let mut places: Vec<_> = ids
            .map(|id| (position(id).unwrap_or_default(), id))
            .collect();
        places.sort_unstable();
        (!places.is_empty()).then_some(Self(places))
    }

    fn diagnostic(
        &self,
        code: &str,
        message: impl FnOnce(usize, &str) -> String,
    ) -> CapabilityDiagnostic {
        let count = self.0.len();
        let named = self.0.iter().take(MAX_SAMPLES);
        let mut samples: Vec<String> = named
            .map(|((line, _), id)| match line {
                0 => format!("`{id}`"),
                line => format!("`{id}` (line {line})"),
            })
            .collect();
        if count > MAX_SAMPLES {
            samples.push(format!("and {} more", count - MAX_SAMPLES));
        }
        CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: self.0.first().map(|(_, id)| id.as_str().to_owned()),
            message: message(count, &samples.join(", ")),
        }
    }
}
