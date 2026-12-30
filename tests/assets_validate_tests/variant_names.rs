use akort_design::assets::{ValidationMode, validate_document};
use akort_design::ir::{AkDesignDocument, LintSeverity, NodeId, NodeKind, SourceId};
use akort_design::limits::DesignLimits;

use crate::common::{node, simple_doc};

fn named(kind: NodeKind, parent: Option<NodeKind>, name: &str) -> AkDesignDocument {
    let mut subject = node("subject", name, kind);
    subject.source_id = Some(SourceId::new("subject").expect("source id"));
    let Some(parent) = parent else {
        return simple_doc(vec![subject], vec!["subject"]);
    };
    let mut outer = node("outer", "Button", parent);
    outer.source_id = Some(SourceId::new("outer").expect("source id"));
    outer.children = vec![NodeId::new("subject")];
    subject.parent = Some(NodeId::new("outer"));
    simple_doc(vec![outer, subject], vec!["outer"])
}

fn found(doc: &AkDesignDocument, mode: ValidationMode) -> Vec<(String, String)> {
    let issues = validate_document(doc, mode, &DesignLimits::default()).expect("validation");
    let issues = issues.into_iter().map(|issue| {
        assert_eq!(issue.severity, LintSeverity::Error);
        assert_eq!(issue.node_id.as_deref(), Some("subject"));
        (issue.rule, issue.message)
    });
    issues.collect()
}

fn variant(name: &str) -> Vec<(String, String)> {
    let doc = named(NodeKind::Component, Some(NodeKind::ComponentSet), name);
    assert_eq!(found(&doc, ValidationMode::LosslessImport), []);
    found(&doc, ValidationMode::StrictAuthoring)
}

#[test]
fn variants_of_a_set_may_have_key_value_names() {
    for name in [
        "State=Default",
        "State=Hover, Size=Small",
        "State=Hover,Size=Small",
        "Icon Position = Far left , size=2x",
        "Ratio=a=b",
        "Selected",
    ] {
        assert_eq!(variant(name), [], "{name}");
    }
}

#[test]
fn broken_variant_names_say_what_is_wrong() {
    for (name, problem) in [
        ("=Hover", "has an empty key in `=Hover`"),
        ("State=", "has an empty value for key `State`"),
        ("State= , Size=S", "has an empty value for key `State`"),
        (
            "State=Hover, State=Off",
            "has the key `State` more than once",
        ),
        ("State=Hover,", "has a stray comma"),
        (",State=Hover", "has a stray comma"),
        ("State=Hover,, Size=S", "has a stray comma"),
        (
            "State=Hover, Small",
            "has `Small`, which is not `Key=Value`",
        ),
    ] {
        let message = format!("variant `subject` name `{name}` {problem}");
        assert_eq!(
            variant(name),
            [("variant-name-format".to_owned(), message)],
            "{name}"
        );
    }
}

#[test]
fn key_value_names_stay_rejected_outside_a_set() {
    let name = "State=Hover";
    for (kind, parent) in [
        (NodeKind::Component, None),
        (NodeKind::Component, Some(NodeKind::Frame)),
        (NodeKind::ComponentSet, None),
        (NodeKind::ComponentSet, Some(NodeKind::ComponentSet)),
    ] {
        let doc = named(kind, parent, name);
        let message = "component `subject` name `State=Hover` must be PascalCase";
        assert_eq!(
            found(&doc, ValidationMode::StrictAuthoring),
            [("component-pascal-case".to_owned(), message.to_owned())]
        );
    }
    let plain = variant("primary_button");
    assert_eq!(plain[0].0, "component-pascal-case");
}
