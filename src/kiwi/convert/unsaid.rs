//! Counts what a `.fig` file says and the language has no words for: it lives in the envelope alone, so a file built from the text without it lacks it.

use crate::ir::{AkDesignDocument, CapabilityDiagnostic, ImportDiagnostics, WireGuid};
use crate::kiwi::schema_table::KiwiValue;

use super::blob_table::rows_of;
use super::component_props::parse_wire_guid_str;

struct Kind {
    code: &'static str,
    message: &'static str,
    fields: &'static [&'static str],
}

/// Everything that a node or an instance override can state and the importer does not read.
const KINDS: [Kind; 6] = [
    Kind {
        code: "PrototypeNotInText",
        message: "prototype interactions, devices or scrolling cannot be said in the language; they stay in the envelope and are lost in a file built from the text alone",
        fields: &[
            "prototypeInteractions",
            "prototypeStartingPoint",
            "prototypeDevice",
            "prototypeBackgroundColor",
            "scrollDirection",
            "scrollBehavior",
        ],
    },
    Kind {
        code: "VariantValuesNotInText",
        message: "the values of a variant or their order are in the text only as part of names; the fields stay in the envelope and are lost in a file built from the text alone",
        fields: &["variantPropSpecs", "stateGroupPropertyValueOrders"],
    },
    Kind {
        code: "AnnotationNotInText",
        message: "annotations, measurements or the status of sections cannot be said in the language; they stay in the envelope and are lost in a file built from the text alone",
        fields: &[
            "annotations",
            "measurements",
            "sectionStatusInfo",
            "handoffStatusMap",
        ],
    },
    Kind {
        code: "GuidesNotInText",
        message: "layout guides or ruler guides cannot be said in the language; they stay in the envelope and are lost in a file built from the text alone",
        fields: &["layoutGrids", "guides"],
    },
    Kind {
        code: "HangingPunctuationNotInText",
        message: "hanging punctuation cannot be said in the language; it stays in the envelope and is lost in a file built from the text alone",
        fields: &["hangingPunctuation"],
    },
    Kind {
        code: "OtherFieldsNotInText",
        message: "`lockMode`, `textTracking` or `exportBackgroundDisabled` have no words in the language; they stay in the envelope and are lost in a file built from the text alone",
        fields: &["lockMode", "textTracking", "exportBackgroundDisabled"],
    },
];

/// Whether a node with this value differs from one without the field.
fn says_something(value: &KiwiValue) -> bool {
    match value {
        KiwiValue::Null | KiwiValue::Bool(false) => false,
        KiwiValue::Float(number) => *number != 0.0,
        KiwiValue::String(text) => !text.is_empty(),
        KiwiValue::Enum(name, _) => name != "NONE",
        KiwiValue::Array(items) => !items.is_empty(),
        KiwiValue::Object(fields) => !fields.is_empty(),
        _ => true,
    }
}

/// Records each kind once for the node `guid` if the node, or an override of a layer in it, states such a field.
pub(super) fn report(nc: &KiwiValue, guid: WireGuid, diagnostics: &mut ImportDiagnostics) {
    let is_deleted = nc.field("isSoftDeleted").and_then(KiwiValue::as_bool);
    if is_deleted == Some(true) {
        return;
    }
    let rows = rows_of(nc.field("symbolData"), "symbolOverrides");
    for kind in &KINDS {
        let on_node = kind.fields.iter().any(|name| {
            let value = nc.field(name);
            value.is_some_and(says_something)
        });
        // An override may state an empty value on purpose.
        let states = |row: &KiwiValue| kind.fields.iter().any(|name| row.field(name).is_some());
        if on_node || rows.iter().any(states) {
            diagnostics.record(kind.code, kind.message, Some(&guid.to_string()));
        }
    }
}

/// For a text that came from a `.fig` file, as the ids of its nodes show, and has lost its envelope: which fields are gone is known no more.
pub(crate) fn missing_envelope(doc: &AkDesignDocument) -> Option<CapabilityDiagnostic> {
    let has_envelope = doc.preserved.as_ref();
    if has_envelope.is_some_and(|preserved| preserved.has_any_wire_records()) {
        return None;
    }
    let imported = doc.nodes.keys();
    let mut imported = imported.filter(|id| parse_wire_guid_str(id.as_str()).is_some());
    let first = imported.next()?;
    let count = 1 + imported.count();
    Some(CapabilityDiagnostic {
        code: "EnvelopeMissing".to_owned(),
        node_id: Some(first.as_str().to_owned()),
        message: format!(
            "{count} node(s) have the ids of a .fig file, but the project has no envelope of it; what the language cannot say, which the import of that file lists, is not in the result"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(fields: Vec<(&str, KiwiValue)>) -> KiwiValue {
        let fields = fields.into_iter();
        KiwiValue::Object(
            fields
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
        )
    }

    fn word(text: &str) -> KiwiValue {
        KiwiValue::Enum(text.to_owned(), 0)
    }

    fn found(fields: Vec<(&str, KiwiValue)>) -> Vec<(String, u64)> {
        let guid = WireGuid {
            session_id: 1,
            local_id: 2,
        };
        let mut diagnostics = ImportDiagnostics::default();
        report(&object(fields), guid, &mut diagnostics);
        let entries = diagnostics.entries().iter();
        entries
            .map(|(code, entry)| (code.clone(), entry.count))
            .collect()
    }

    fn once(code: &str) -> Vec<(String, u64)> {
        vec![(code.to_owned(), 1)]
    }

    #[test]
    fn a_node_counts_once_for_each_kind() {
        let row = || KiwiValue::Array(vec![object(vec![("x", KiwiValue::Bool(true))])]);
        let node = vec![("annotations", row()), ("measurements", row())];
        assert_eq!(found(node), once("AnnotationNotInText"));
    }

    #[test]
    fn values_that_say_nothing_are_quiet() {
        let node = vec![
            ("exportBackgroundDisabled", KiwiValue::Bool(false)),
            ("layoutGrids", KiwiValue::Array(Vec::new())),
            ("scrollDirection", word("NONE")),
            ("textTracking", KiwiValue::Float(0.0)),
            ("handoffStatusMap", object(Vec::new())),
        ];
        assert_eq!(found(node), []);
    }

    #[test]
    fn an_override_counts_even_if_it_empties_the_field() {
        let row = object(vec![("layoutGrids", KiwiValue::Array(Vec::new()))]);
        let data = object(vec![("symbolOverrides", KiwiValue::Array(vec![row]))]);
        assert_eq!(found(vec![("symbolData", data)]), once("GuidesNotInText"));
    }

    #[test]
    fn only_a_text_with_ids_of_a_fig_file_misses_its_envelope() {
        let doc = |ids: [&str; 2]| {
            let mut doc = AkDesignDocument::default();
            for id in ids {
                let id = crate::ir::NodeId::new(id);
                doc.nodes.insert(id, crate::ir::NodeRecord::default());
            }
            doc
        };
        assert_eq!(missing_envelope(&doc(["card", "card.label"])), None);
        let found = missing_envelope(&doc(["card", "68:15551"])).unwrap();
        assert_eq!(found.node_id.as_deref(), Some("68:15551"));
        assert!(found.message.starts_with("1 node(s)"), "{}", found.message);
    }

    #[test]
    fn a_deleted_node_is_quiet() {
        let node = vec![
            ("isSoftDeleted", KiwiValue::Bool(true)),
            ("lockMode", word("ALL")),
        ];
        assert_eq!(found(node.clone()), []);
        assert_eq!(found(node[1..].to_vec()), once("OtherFieldsNotInText"));
    }
}
