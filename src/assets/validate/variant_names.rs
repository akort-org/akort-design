//! Names of the variants in a component set: `Key=Value, Key2=Value2`, as variant selection reads them.

use std::collections::BTreeSet;

use crate::ir::{AkDesignDocument, LintIssue, LintSeverity, NodeId, NodeKind};
use crate::scene::tree::variant_name_parts;

/// The components that variant selection finds in a component set.
pub(super) fn variant_ids(doc: &AkDesignDocument) -> BTreeSet<&NodeId> {
    let sets = doc.nodes.values();
    sets.filter(|node| node.kind == NodeKind::ComponentSet)
        .flat_map(|set| &set.children)
        .filter(|id| {
            let child = doc.nodes.get(*id);
            child.is_some_and(|child| child.kind == NodeKind::Component)
        })
        .collect()
}

/// Whether `name` is meant as `Key=Value` pairs and not as a plain component name.
pub(super) fn has_pair_syntax(name: &str) -> bool {
    name.contains(['=', ','])
}

pub(super) fn variant_name_issue(node_id: &str, name: &str) -> Option<LintIssue> {
    let problem = variant_name_problem(name)?;
    Some(LintIssue {
        rule: "variant-name-format".to_owned(),
        severity: LintSeverity::Error,
        node_id: Some(node_id.to_owned()),
        file: None,
        line: None,
        message: format!("variant `{node_id}` name `{name}` {problem}"),
        fix_hint: Some("name the variant `Key=Value` or `Key=Value, Key2=Value2`".to_owned()),
    })
}

fn variant_name_problem(name: &str) -> Option<String> {
    let mut keys = BTreeSet::new();
    for (part, pair) in variant_name_parts(name) {
        match pair {
            None if part.is_empty() => return Some("has a stray comma".to_owned()),
            None if part.contains('=') => {
                return Some(format!("has an empty key in `{part}`"));
            }
            None => return Some(format!("has `{part}`, which is not `Key=Value`")),
            Some((key, "")) => return Some(format!("has an empty value for key `{key}`")),
            Some((key, _)) if !keys.insert(key) => {
                return Some(format!("has the key `{key}` more than once"));
            }
            Some(_) => {}
        }
    }
    None
}
