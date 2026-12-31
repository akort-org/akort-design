use std::time::{Duration, Instant};

use super::*;
use crate::engine::resolve_document_view;
use crate::ir::{ExpandedInstance, PageMeta, WireGuid};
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

/// 20,000 booleans in one frame: a list of all siblings for each would be 400 million visits, which took minutes.
#[test]
fn many_booleans_of_one_frame_are_judged_at_once() {
    const COUNT: usize = 20_000;
    let ids: Vec<String> = (0..COUNT).map(|i| format!("b{i}")).collect();
    let names: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut nodes = vec![node("frame", NodeKind::Frame, None, &names)];
    let booleans = names.iter();
    nodes.extend(booleans.map(|id| node(id, NodeKind::BooleanOperation, Some("frame"), &[])));
    let mut view = ResolvedView::default();
    for own in &nodes {
        let occ_id = OccurrenceId::new(own.id.as_str());
        let layer = ExpandedInstance {
            occurrence_id: occ_id.clone(),
            source_node_id: own.id.clone(),
            component_id: None,
            parent: own.parent.as_ref().map(|id| OccurrenceId::new(id.as_str())),
            children: own
                .children
                .iter()
                .map(|id| OccurrenceId::new(id.as_str()))
                .collect(),
            effective_node: own.clone(),
        };
        let side = if own.kind == NodeKind::Frame {
            80.0
        } else {
            40.0
        };
        let laid_out = LayoutBox {
            width: side,
            height: side,
            ..LayoutBox::default()
        };
        view.layout.insert(occ_id.clone(), laid_out);
        view.instances.insert(occ_id, layer);
    }
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|own| (own.id.clone(), own)).collect(),
        ..AkDesignDocument::default()
    };
    let mut found = IgnoredInput::new(&doc);
    let start = Instant::now();
    report_unscaled_booleans(&doc, &view, &mut found);
    let took = start.elapsed();
    assert_eq!(found.into_diagnostics().len(), COUNT);
    assert!(took < Duration::from_secs(10), "{took:?}");
}
