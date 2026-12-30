use std::collections::BTreeMap;

use crate::error::DesignError;
use crate::ir::{
    AkDesignDocument, InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta,
    SourceId,
};
use crate::vcs::{MergeResult, merge_scenes, validate_document_invariants};

fn node(id: &str, source_id: Option<&str>, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: source_id.map(|s| SourceId::new(s).unwrap()),
        kind,
        name: format!("Layer {id}"),
        width: 10.0,
        height: 10.0,
        ..NodeRecord::default()
    }
}

fn child(id: &str, parent: &str, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        parent: Some(NodeId::new(parent)),
        ..node(id, None, kind)
    }
}

fn clear(target_path: &str) -> InstanceOverride {
    InstanceOverride {
        target_path: target_path.to_owned(),
        value: OverrideValue::Fills(Vec::new()),
    }
}

fn instance(component_id: &str, overrides: Vec<InstanceOverride>) -> NodeRecord {
    NodeRecord {
        component_id: Some(NodeId::new(component_id)),
        instance_overrides: overrides,
        ..node("inst", None, NodeKind::Instance)
    }
}

/// `comp_a_id` names the component whose source id is `lib.a` in every document.
fn doc(comp_a_id: &str, inst: Option<NodeRecord>) -> AkDesignDocument {
    let mut nodes: BTreeMap<NodeId, NodeRecord> = BTreeMap::new();
    let all = [
        node(comp_a_id, Some("lib.a"), NodeKind::Component),
        node("comp-b", None, NodeKind::Component),
        node("comp-c", None, NodeKind::Component),
        node("set", None, NodeKind::ComponentSet),
        child("label-a", comp_a_id, NodeKind::Rectangle),
        child("label-b", "comp-b", NodeKind::Rectangle),
        child("variant-1", "set", NodeKind::Component),
        child("variant-2", "set", NodeKind::Component),
    ];
    for record in all.into_iter().chain(inst) {
        nodes.insert(record.id.clone(), record);
    }
    for (parent, children) in [
        (comp_a_id, vec!["label-a"]),
        ("comp-b", vec!["label-b"]),
        ("set", vec!["variant-1", "variant-2"]),
    ] {
        nodes.get_mut(&NodeId::new(parent)).unwrap().children =
            children.into_iter().map(NodeId::new).collect();
    }
    let mut root_children: Vec<NodeId> = [comp_a_id, "comp-b", "comp-c", "set"]
        .into_iter()
        .map(NodeId::new)
        .collect();
    if nodes.contains_key(&NodeId::new("inst")) {
        root_children.push(NodeId::new("inst"));
    }
    AkDesignDocument {
        name: "root-override".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Page".to_owned(),
            background: None,
            background_token: None,
            root_children,
        }],
        nodes,
        ..AkDesignDocument::default()
    }
}

fn doc_with(component_id: &str, overrides: Vec<InstanceOverride>) -> AkDesignDocument {
    doc("comp-a", Some(instance(component_id, overrides)))
}

fn merge(
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
) -> MergeResult {
    for input in [base, ours, theirs] {
        validate_document_invariants(input).unwrap();
    }
    merge_scenes(base, ours, theirs).unwrap()
}

fn assert_instance(merged: &MergeResult, component_id: &str, overrides: &[InstanceOverride]) {
    let inst = &merged.document.nodes[&NodeId::new("inst")];
    assert_eq!(inst.component_id, Some(NodeId::new(component_id)));
    assert_eq!(inst.instance_overrides, overrides);
}

fn conflict_properties(merged: &MergeResult) -> Vec<&str> {
    merged
        .conflicts
        .iter()
        .map(|c| c.property.as_str())
        .collect()
}

#[test]
fn root_fills_validate_for_component_and_component_set() {
    for (component_id, target) in [
        ("comp-a", "comp-a"),
        ("comp-a", "lib.a"),
        ("set", "set"),
        ("set", "variant-1"),
        ("variant-2", "variant-2"),
    ] {
        validate_document_invariants(&doc_with(component_id, vec![clear(target)])).unwrap();
    }
    for (component_id, target) in [("comp-a", "comp-b"), ("set", "variant-2"), ("comp-a", "")] {
        assert!(matches!(
            validate_document_invariants(&doc_with(component_id, vec![clear(target)])),
            Err(DesignError::Validation(_))
        ));
    }
}

#[test]
fn non_fill_override_at_component_root_is_rejected_with_reason() {
    for (component_id, target) in [("comp-a", "comp-a"), ("set", "set"), ("set", "variant-1")] {
        let opacity = InstanceOverride {
            target_path: target.to_owned(),
            value: OverrideValue::Opacity(0.5),
        };
        let err = validate_document_invariants(&doc_with(component_id, vec![opacity])).unwrap_err();
        assert!(
            err.to_string()
                .contains("itself, where only Fills overrides are supported"),
            "{err}"
        );
    }
}

#[test]
fn component_id_remap_retargets_root_fill() {
    let theirs = |target: &str| doc("theirs-a", Some(instance("theirs-a", vec![clear(target)])));
    let without_instance = doc("comp-a", None);
    let without_clear = doc_with("comp-a", Vec::new());
    for base in [&without_instance, &without_clear] {
        let merged = merge(base, base, &theirs("theirs-a"));
        assert!(merged.conflicts.is_empty());
        assert_instance(&merged, "comp-a", &[clear("comp-a")]);

        let merged = merge(base, base, &theirs("lib.a"));
        assert!(merged.conflicts.is_empty());
        assert_instance(&merged, "comp-a", &[clear("lib.a")]);
    }
}

#[test]
fn component_swap_on_one_side_retargets_the_other_sides_clear() {
    let base = doc_with("comp-a", Vec::new());
    let swapped = doc_with("comp-b", Vec::new());
    for target in ["comp-a", "lib.a"] {
        let cleared = doc_with("comp-a", vec![clear(target)]);
        for (ours, theirs) in [(&swapped, &cleared), (&cleared, &swapped)] {
            let merged = merge(&base, ours, theirs);
            assert!(merged.conflicts.is_empty());
            assert_instance(&merged, "comp-b", &[clear("comp-b")]);
        }
    }
}

#[test]
fn component_swap_that_carries_its_clear_is_not_an_override_edit() {
    let base = doc_with("comp-a", vec![clear("comp-a")]);
    let swapped = doc_with("set", vec![clear("set")]);
    let removed = doc_with("comp-a", Vec::new());

    let merged = merge(&base, &swapped, &base);
    assert!(merged.conflicts.is_empty());
    assert_instance(&merged, "set", &[clear("set")]);

    for (ours, theirs) in [(&swapped, &removed), (&removed, &swapped)] {
        let merged = merge(&base, ours, theirs);
        assert!(merged.conflicts.is_empty());
        assert_instance(&merged, "set", &[]);
    }
}

#[test]
fn equivalent_clears_on_both_sides_do_not_conflict() {
    let base = doc_with("comp-a", Vec::new());
    let by_id = doc_with("comp-a", vec![clear("comp-a")]);
    let by_source = doc_with("comp-a", vec![clear("lib.a")]);
    let merged = merge(&base, &by_id, &by_source);
    assert!(merged.conflicts.is_empty());
    assert_instance(&merged, "comp-a", &[clear("comp-a")]);

    let on_b = doc_with("comp-b", vec![clear("comp-b")]);
    let on_c = doc_with("comp-c", vec![clear("comp-c")]);
    let merged = merge(&base, &on_b, &on_c);
    assert_eq!(conflict_properties(&merged), ["component_id"]);
    assert_instance(&merged, "comp-b", &[clear("comp-b")]);

    let merged = merge(&base, &by_id, &on_b);
    assert!(merged.conflicts.is_empty());
    assert_instance(&merged, "comp-b", &[clear("comp-b")]);
}

#[test]
fn same_instance_added_on_both_sides_with_renumbered_component_does_not_conflict() {
    let base = doc("comp-a", None);
    let ours = doc_with("comp-a", vec![clear("comp-a")]);
    let theirs = doc(
        "theirs-a",
        Some(instance("theirs-a", vec![clear("theirs-a")])),
    );
    let merged = merge(&base, &ours, &theirs);
    assert!(merged.conflicts.is_empty());
    assert_instance(&merged, "comp-a", &[clear("comp-a")]);
}

#[test]
fn fill_on_descendant_sharing_the_component_id_is_not_retargeted() {
    let with_alias = |component_id: &str, overrides: Vec<InstanceOverride>| {
        let mut out = doc_with(component_id, overrides);
        for label in ["label-a", "label-b"] {
            out.nodes.get_mut(&NodeId::new(label)).unwrap().name = "comp-a".to_owned();
        }
        out
    };
    let base = with_alias("comp-a", Vec::new());
    let ours = with_alias("comp-b", Vec::new());
    let theirs = with_alias("comp-a", vec![clear("comp-a")]);
    let merged = merge(&base, &ours, &theirs);
    assert!(merged.conflicts.is_empty());
    assert_instance(&merged, "comp-b", &[clear("comp-a")]);
}
