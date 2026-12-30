use super::*;
use crate::engine::resolve_document_view;
use crate::ir::{PageMeta, WireGuid};
use crate::limits::DesignLimits;
use crate::text_icons::CosmicTextShaper;

fn node(id: &str, kind: NodeKind, parent: Option<&str>, children: &[&str]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind,
        parent: parent.map(NodeId::new),
        children: children.iter().map(|id| NodeId::new(*id)).collect(),
        width: 40.0,
        height: 40.0,
        ..NodeRecord::default()
    }
}

/// Component `c` with a boolean over its whole box, shown at twice the width by `a` and the height by `b`.
fn document() -> AkDesignDocument {
    let instance = |id: &str, width: f32, height: f32| NodeRecord {
        component_id: Some(NodeId::new("c")),
        width,
        height,
        ..node(id, NodeKind::Instance, None, &[])
    };
    let nodes = [
        node("c", NodeKind::Component, None, &["bool"]),
        node("bool", NodeKind::BooleanOperation, Some("c"), &["leaf"]),
        node("leaf", NodeKind::Rectangle, Some("bool"), &[]),
        instance("a", 80.0, 40.0),
        instance("b", 40.0, 80.0),
    ];
    AkDesignDocument {
        pages: vec![PageMeta {
            id: NodeId::new("p"),
            root_children: ["c", "a", "b"].map(NodeId::new).into(),
            ..PageMeta::default()
        }],
        nodes: nodes.map(|node| (node.id.clone(), node)).into(),
        ..AkDesignDocument::default()
    }
}

fn reported(doc: &AkDesignDocument) -> Vec<String> {
    let shaper = CosmicTextShaper::new();
    let limits = DesignLimits::default();
    let view = resolve_document_view(doc, None, None, &shaper, &limits).expect("resolve");
    let found = view.diagnostics.into_iter();
    found
        .filter(|diag| diag.code == "BooleanNotScaled")
        .map(|diag| diag.message)
        .collect()
}

#[test]
fn all_instances_of_a_boolean_give_one_finding() {
    let found = reported(&document());
    let [message] = found.as_slice() else {
        panic!("expected one finding, got {found:?}");
    };
    assert!(message.contains("keeps its size while `a`"), "{message}");
}

#[test]
fn an_imported_boolean_is_not_reported() {
    let mut doc = document();
    let boolean = doc.nodes.get_mut(&NodeId::new("bool")).expect("boolean");
    boolean.wire_guid = Some(WireGuid::new(1, 2));
    assert_eq!(reported(&doc), Vec::<String>::new());
}
