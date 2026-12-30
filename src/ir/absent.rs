//! What a document from a `.fig` file asks for and the file does not hold, such as a component of a library.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, NodeId, NodeKind, OverrideValue, PreservedFigData,
    WireGuid,
};
use crate::vcs::merge3::invariants::{
    collect_node_token_refs, collect_page_token_ref, collect_style_token_refs,
};
use crate::vcs::token_refs::ref_base;

/// Whether `reference` is the id of a record in a `.fig` file, which nobody writes by hand.
///
/// Such a reference may lead nowhere, because Figma saves files with instances of components that they lack. Any other reference that leads nowhere is a mistake.
pub(crate) fn is_file_reference(reference: &str) -> bool {
    WireGuid::parse(reference).is_some()
}

/// The id in a token or style reference that names a record of a `.fig` file, without its `$` or `@`.
pub(crate) fn file_id(reference: &str) -> Option<&str> {
    let reference = ref_base(reference.trim());
    let id = reference.strip_prefix(['$', '@']).unwrap_or(reference);
    let id = id.trim_start();
    is_file_reference(id).then_some(id)
}

/// The id of a variable of the file that `doc` does not have. What is stored beside it holds.
pub(crate) fn absent_token<'r>(doc: &AkDesignDocument, reference: &'r str) -> Option<&'r str> {
    let id = file_id(reference)?;
    let mut collections = doc.collections.values();
    (!collections.any(|own| own.variables.contains_key(id))).then_some(id)
}

/// The id of a style of the file that `doc` does not have. What is stored beside it holds.
pub(crate) fn absent_style<'r>(doc: &AkDesignDocument, reference: &'r str) -> Option<&'r str> {
    file_id(reference).filter(|id| !doc.styles.contains_key(*id))
}

/// The components of the file that `node` asks for, itself or for a layer in it.
fn asked_components(node: &crate::ir::NodeRecord) -> impl Iterator<Item = &NodeId> {
    let own = node.component_id.iter();
    let own = own.filter(|_| node.kind == NodeKind::Instance);
    let swaps = node.instance_overrides.iter();
    let swaps = swaps.filter_map(|own| match &own.value {
        OverrideValue::ComponentSwap(id) => Some(id),
        _ => None,
    });
    own.chain(swaps)
}

/// One line for each component that is not in the document, with the number of instances that use or swap it in.
fn absent_components(doc: &AkDesignDocument) -> impl Iterator<Item = CapabilityDiagnostic> {
    let mut absent: BTreeMap<&NodeId, (u32, &NodeId)> = BTreeMap::new();
    for node in doc.nodes.values() {
        let mut last = None;
        for id in asked_components(node) {
            if last == Some(id) || !is_absent(doc, id) {
                continue;
            }
            last = Some(id);
            absent.entry(id).or_insert((0, &node.id)).0 += 1;
        }
    }
    absent.into_iter().map(|(id, (count, first))| CapabilityDiagnostic {
        code: "ComponentNotInFile".to_owned(),
        node_id: Some(first.as_str().to_owned()),
        message: format!(
            "the component `{id}` is not in the file; {count} instance(s) keep the reference and show only what they state themselves"
        ),
    })
}

/// Whether `id` names a record of the file that the import did not have either; one that somebody deleted since is a mistake.
pub(crate) fn is_absent(doc: &AkDesignDocument, id: &NodeId) -> bool {
    let is_gone = is_file_reference(id.as_str()) && !doc.nodes.contains_key(id);
    is_gone && !was_imported(doc.preserved.as_deref(), id)
}

/// Whether the text had the layer `id` when it was written beside `preserved`.
pub(crate) fn was_imported(preserved: Option<&PreservedFigData>, id: &NodeId) -> bool {
    preserved.is_some_and(|own| own.baseline_node_digests.contains_key(id))
}

/// One line for each token that is not in the document, with the number of layers and styles that use it.
fn absent_tokens(doc: &AkDesignDocument) -> impl Iterator<Item = CapabilityDiagnostic> {
    let mut absent: BTreeMap<String, (u32, Option<&NodeId>)> = BTreeMap::new();
    let mut count = |mut tokens: Vec<(String, String)>, node| {
        tokens.retain(|(_, token)| absent_token(doc, token).is_some());
        for (_, token) in &mut tokens {
            token.truncate(ref_base(token).len());
        }
        tokens.sort_by(|a, b| a.1.cmp(&b.1));
        tokens.dedup_by(|a, b| a.1 == b.1);
        for (_, token) in tokens {
            absent.entry(token).or_insert((0, node)).0 += 1;
        }
    };
    for node in doc.nodes.values() {
        let mut tokens = Vec::new();
        collect_node_token_refs(node, &mut tokens);
        count(tokens, Some(&node.id));
    }
    for style in doc.styles.values() {
        let mut tokens = Vec::new();
        collect_style_token_refs(style, &mut tokens);
        count(tokens, None);
    }
    for page in &doc.pages {
        let mut tokens = Vec::new();
        collect_page_token_ref(page, &mut tokens);
        count(tokens, Some(&page.id));
    }
    absent.into_iter().map(|(token, (count, first))| CapabilityDiagnostic {
        code: "TokenNotInFile".to_owned(),
        node_id: first.map(|id| id.as_str().to_owned()),
        message: format!(
            "the variable `{token}` is not in the file; {count} layer(s), page(s) or style(s) keep the reference and the value that they store beside it"
        ),
    })
}

/// One line for each style that is not in the document, with the number of layers that use it.
fn absent_styles(doc: &AkDesignDocument) -> impl Iterator<Item = CapabilityDiagnostic> {
    let mut absent: BTreeMap<&str, (u32, &NodeId)> = BTreeMap::new();
    for node in doc.nodes.values() {
        let mut last = None;
        for style in node.style_refs.values().map(String::as_str) {
            if last == Some(style) || absent_style(doc, style).is_none() {
                continue;
            }
            last = Some(style);
            absent.entry(style).or_insert((0, &node.id)).0 += 1;
        }
    }
    absent.into_iter().map(|(style, (count, first))| CapabilityDiagnostic {
        code: "StyleNotInFile".to_owned(),
        node_id: Some(first.as_str().to_owned()),
        message: format!(
            "the style `{style}` is not in the file; {count} layer(s) keep the reference and the values that they store beside it"
        ),
    })
}

/// All that `doc` names and does not hold.
pub(crate) fn absent_records(doc: &AkDesignDocument) -> impl Iterator<Item = CapabilityDiagnostic> {
    let components = absent_components(doc);
    components
        .chain(absent_tokens(doc))
        .chain(absent_styles(doc))
}

#[cfg(test)]
mod tests {
    use super::file_id;

    #[test]
    fn only_numeric_pairs_are_ids_of_a_file() {
        for id in ["1:2", "0:0", "4294967295:4294967294"] {
            assert_eq!(file_id(id), Some(id));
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
            "4294967296:1",
            "VariableID:1:2",
            "$color.brand",
            "$$1:2",
        ] {
            assert_eq!(file_id(other), None, "`{other}`");
        }
        assert_eq!(file_id("$1:2"), Some("1:2"));
        assert_eq!(file_id("$1:2{12.5%}"), Some("1:2"));
        assert_eq!(file_id("1:2{12.5}"), None);
        assert_eq!(file_id(" @1:2 "), Some("1:2"));
    }
}
