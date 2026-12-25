use std::collections::BTreeMap;

use akort_design::error::ErrorCode;
use akort_design::ir::{
    AkDesignDocument, FontSpec, NodeId, NodeKind, NodeRecord, OccurrenceId, Paint, PaintKind,
    SharedStyle, SharedStyleKind, Stroke, TextData, TextStyle, ThemeOverlay, VariableBindings,
    VariableType, VariableValue,
};
use akort_design::limits::{DEFAULT_MAX_MATRIX, DesignLimits, HARD_MAX_NODES};
use akort_design::variables::resolve::resolve_document_bindings_with_limits;
use akort_design::variables::{
    MAX_ALIAS_HOPS, effective_modes_for_node, enumerate_mode_matrices, get_variable_defs,
    resolve_document_bindings, resolve_node_value, resolve_tokens,
};

use crate::common::{
    hex, layered_theme_doc, make_collection, make_var, nested_instance_limits_doc,
};

#[test]
fn multi_hop_alias_chain_across_collections() {
    let mut doc = layered_theme_doc();
    doc.collections
        .get_mut("Components")
        .unwrap()
        .variables
        .insert(
            "cta.fill".to_owned(),
            make_var(
                "cta.fill",
                VariableType::Color,
                vec![(
                    "default",
                    VariableValue::Alias {
                        collection: "Components".to_owned(),
                        name: "button.bg".to_owned(),
                    },
                )],
                None,
            )
            .1,
        );

    let resolved = resolve_tokens(&doc, None).expect("resolve 4-hop chain");
    assert_eq!(
        resolved.values.get("Components.cta.fill"),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );

    let dark_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Semantic".to_owned(), "dark".to_owned())]),
        ..Default::default()
    };
    let dark_resolved = resolve_tokens(&doc, Some(&dark_overlay)).expect("resolve dark chain");
    assert_eq!(
        dark_resolved.values.get("Components.cta.fill"),
        Some(&VariableValue::Color(hex("#93c5fd")))
    );
}

#[test]
fn alias_cycle_detection_self_two_and_three_hop() {
    let self_cycle = AkDesignDocument {
        collections: BTreeMap::from([make_collection(
            "A",
            "m",
            vec![("m", "M")],
            vec![make_var(
                "loop",
                VariableType::Color,
                vec![(
                    "m",
                    VariableValue::Alias {
                        collection: "A".to_owned(),
                        name: "loop".to_owned(),
                    },
                )],
                None,
            )],
        )]),
        ..Default::default()
    };
    let err = resolve_tokens(&self_cycle, None).expect_err("self cycle must fail");
    assert_eq!(err.code(), ErrorCode::ValidationError);
    assert!(err.to_string().contains("A.loop -> A.loop"));

    let two_hop = AkDesignDocument {
        collections: BTreeMap::from([make_collection(
            "A",
            "m",
            vec![("m", "M")],
            vec![
                make_var(
                    "x",
                    VariableType::Color,
                    vec![(
                        "m",
                        VariableValue::Alias {
                            collection: "A".to_owned(),
                            name: "y".to_owned(),
                        },
                    )],
                    None,
                ),
                make_var(
                    "y",
                    VariableType::Color,
                    vec![(
                        "m",
                        VariableValue::Alias {
                            collection: "A".to_owned(),
                            name: "x".to_owned(),
                        },
                    )],
                    None,
                ),
            ],
        )]),
        ..Default::default()
    };
    let err = resolve_tokens(&two_hop, None).expect_err("2-hop cycle must fail");
    assert_eq!(err.code(), ErrorCode::ValidationError);
    assert!(err.to_string().contains("A.x -> A.y -> A.x"));

    let three_hop = AkDesignDocument {
        collections: BTreeMap::from([
            make_collection(
                "A",
                "m",
                vec![("m", "M")],
                vec![make_var(
                    "n1",
                    VariableType::Color,
                    vec![(
                        "m",
                        VariableValue::Alias {
                            collection: "B".to_owned(),
                            name: "n2".to_owned(),
                        },
                    )],
                    None,
                )],
            ),
            make_collection(
                "B",
                "m",
                vec![("m", "M")],
                vec![make_var(
                    "n2",
                    VariableType::Color,
                    vec![(
                        "m",
                        VariableValue::Alias {
                            collection: "C".to_owned(),
                            name: "n3".to_owned(),
                        },
                    )],
                    None,
                )],
            ),
            make_collection(
                "C",
                "m",
                vec![("m", "M")],
                vec![make_var(
                    "n3",
                    VariableType::Color,
                    vec![(
                        "m",
                        VariableValue::Alias {
                            collection: "A".to_owned(),
                            name: "n1".to_owned(),
                        },
                    )],
                    None,
                )],
            ),
        ]),
        ..Default::default()
    };
    let err = resolve_tokens(&three_hop, None).expect_err("3-hop cycle must fail");
    assert_eq!(err.code(), ErrorCode::ValidationError);
    assert!(err.to_string().contains("A.n1 -> B.n2 -> C.n3 -> A.n1"));
}

#[test]
fn alias_max_hop_guard_rejects_excessive_chain() {
    let mut vars = Vec::new();
    let count = MAX_ALIAS_HOPS + 2;
    for i in 0..count {
        let name = format!("v{i}");
        let val = if i + 1 < count {
            VariableValue::Alias {
                collection: "Chain".to_owned(),
                name: format!("v{}", i + 1),
            }
        } else {
            VariableValue::Float(1.0)
        };
        vars.push(make_var(&name, VariableType::Float, vec![("m", val)], None));
    }
    let doc = AkDesignDocument {
        collections: BTreeMap::from([make_collection("Chain", "m", vec![("m", "M")], vars)]),
        ..Default::default()
    };
    let err = resolve_tokens(&doc, None).expect_err("excessive alias chain must fail");
    assert_eq!(err.code(), ErrorCode::ValidationError);
    assert!(err.to_string().contains("maximum depth"));
}

#[test]
fn mode_inheritance_and_nested_pinned_modes() {
    let mut doc = layered_theme_doc();
    let root_id = NodeId::new("screen.root");
    let panel_id = NodeId::new("screen.dark-panel");
    let nested_id = NodeId::new("screen.nested-light");

    doc.nodes.insert(
        root_id.clone(),
        NodeRecord {
            id: root_id.clone(),
            children: vec![panel_id.clone()],
            kind: NodeKind::Frame,
            name: "Root".to_owned(),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        panel_id.clone(),
        NodeRecord {
            id: panel_id.clone(),
            parent: Some(root_id.clone()),
            children: vec![nested_id.clone()],
            kind: NodeKind::Frame,
            name: "DarkPanel".to_owned(),
            pinned_modes: BTreeMap::from([("Semantic".to_owned(), "dark".to_owned())]),
            variable_bindings: VariableBindings {
                fields: BTreeMap::from([("bg".to_owned(), "$Components.card.bg".to_owned())]),
            },
            ..Default::default()
        },
    );
    doc.nodes.insert(
        nested_id.clone(),
        NodeRecord {
            id: nested_id.clone(),
            parent: Some(panel_id.clone()),
            kind: NodeKind::Frame,
            name: "NestedLight".to_owned(),
            pinned_modes: BTreeMap::from([("Semantic".to_owned(), "light".to_owned())]),
            variable_bindings: VariableBindings {
                fields: BTreeMap::from([("bg".to_owned(), "$Components.card.bg".to_owned())]),
            },
            ..Default::default()
        },
    );

    let panel_modes = effective_modes_for_node(&doc, &panel_id, None).expect("panel modes");
    assert_eq!(
        panel_modes.get("Semantic").map(String::as_str),
        Some("dark")
    );

    let nested_modes = effective_modes_for_node(&doc, &nested_id, None).expect("nested modes");
    assert_eq!(
        nested_modes.get("Semantic").map(String::as_str),
        Some("light")
    );

    let panel_card =
        resolve_node_value(&doc, &panel_id, "Components", "card.bg", None).expect("panel card");
    assert_eq!(panel_card, VariableValue::Color(hex("#0f172a")));

    let nested_card =
        resolve_node_value(&doc, &nested_id, "Components", "card.bg", None).expect("nested card");
    assert_eq!(nested_card, VariableValue::Color(hex("#f8fafc")));

    let overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Semantic".to_owned(), "dark".to_owned())]),
        ..Default::default()
    };
    let (_, bindings) = resolve_document_bindings(&doc, Some(&overlay)).expect("doc bindings");
    assert_eq!(
        bindings
            .node_values
            .get(&OccurrenceId::new("screen.nested-light"))
            .and_then(|m| m.get("bg")),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
}

#[test]
fn mode_matrix_enumeration_and_default_max_matrix_limit() {
    let doc = AkDesignDocument {
        collections: BTreeMap::from([
            make_collection("A", "m1", vec![("m2", "M2"), ("m1", "M1")], Vec::new()),
            make_collection("B", "x", vec![("y", "Y"), ("x", "X")], Vec::new()),
        ]),
        ..Default::default()
    };

    let matrices = enumerate_mode_matrices(&doc, DEFAULT_MAX_MATRIX).expect("4 combos");
    assert_eq!(matrices.len(), 4);
    assert_eq!(matrices[0].get("A").map(String::as_str), Some("m1"));
    assert_eq!(matrices[0].get("B").map(String::as_str), Some("x"));
    assert_eq!(matrices[3].get("A").map(String::as_str), Some("m2"));
    assert_eq!(matrices[3].get("B").map(String::as_str), Some("y"));

    let oversized = AkDesignDocument {
        collections: BTreeMap::from([
            make_collection(
                "C1",
                "a",
                vec![("a", "A"), ("b", "B"), ("c", "C")],
                Vec::new(),
            ),
            make_collection(
                "C2",
                "a",
                vec![("a", "A"), ("b", "B"), ("c", "C")],
                Vec::new(),
            ),
            make_collection("C3", "a", vec![("a", "A"), ("b", "B")], Vec::new()),
        ]),
        ..Default::default()
    };
    let err =
        enumerate_mode_matrices(&oversized, DEFAULT_MAX_MATRIX).expect_err("18 > 16 must fail");
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

#[test]
fn subtree_variable_defs_follows_descendant_pinned_modes_and_filters_unrelated_collections() {
    let mut doc = AkDesignDocument {
        collections: BTreeMap::from([
            make_collection(
                "Base",
                "default",
                vec![("default", "Default")],
                vec![
                    make_var(
                        "light-surface",
                        VariableType::Color,
                        vec![("default", VariableValue::Color(hex("#ffffff")))],
                        None,
                    ),
                    make_var(
                        "dark-surface",
                        VariableType::Color,
                        vec![("default", VariableValue::Color(hex("#0b1120")))],
                        None,
                    ),
                ],
            ),
            make_collection(
                "Semantic",
                "light",
                vec![("light", "Light"), ("dark", "Dark")],
                vec![make_var(
                    "surface",
                    VariableType::Color,
                    vec![
                        (
                            "light",
                            VariableValue::Alias {
                                collection: "Base".to_owned(),
                                name: "light-surface".to_owned(),
                            },
                        ),
                        (
                            "dark",
                            VariableValue::Alias {
                                collection: "Base".to_owned(),
                                name: "dark-surface".to_owned(),
                            },
                        ),
                    ],
                    None,
                )],
            ),
            make_collection(
                "UnrelatedCol",
                "v1",
                vec![("v1", "V1"), ("v2", "V2")],
                vec![make_var(
                    "noise",
                    VariableType::Color,
                    vec![
                        ("v1", VariableValue::Color(hex("#abcdef"))),
                        ("v2", VariableValue::Color(hex("#fedcba"))),
                    ],
                    None,
                )],
            ),
        ]),
        ..Default::default()
    };

    let root_id = NodeId::new("screen.root");
    let dark_child_id = NodeId::new("screen.dark-child");
    doc.nodes.insert(
        root_id.clone(),
        NodeRecord {
            id: root_id.clone(),
            children: vec![dark_child_id.clone()],
            kind: NodeKind::Frame,
            name: "Root".to_owned(),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        dark_child_id.clone(),
        NodeRecord {
            id: dark_child_id,
            parent: Some(root_id),
            kind: NodeKind::Frame,
            name: "DarkChild".to_owned(),
            pinned_modes: BTreeMap::from([("Semantic".to_owned(), "dark".to_owned())]),
            fills: vec![Paint {
                kind: PaintKind::Solid {
                    color: hex("#000000"),
                    token_ref: Some("Semantic.surface".to_owned()),
                },
                ..Default::default()
            }],
            ..Default::default()
        },
    );

    let json_report =
        get_variable_defs(&doc, Some("screen.root"), None, Some("json")).expect("json subtree");
    assert!(
        json_report.values.contains_key("Base.dark-surface"),
        "must follow dark-pinned child's active alias branch: {:?}",
        json_report.values
    );
    assert!(
        !json_report.values.contains_key("Base.light-surface"),
        "must not leak inactive light alias branch: {:?}",
        json_report.values
    );
    assert!(!json_report.collections.contains_key("UnrelatedCol"));
    let json_text = json_report.formatted.as_deref().unwrap_or("");
    assert!(!json_text.contains("UnrelatedCol"));
    assert!(json_text.contains("Base.dark-surface"));

    let css_report =
        get_variable_defs(&doc, Some("screen.root"), None, Some("css")).expect("css subtree");
    let css_text = css_report.formatted.as_deref().unwrap_or("");
    assert!(!css_text.contains("unrelatedcol"));
    assert!(css_text.contains("--base-dark-surface"));

    let dtcg_report =
        get_variable_defs(&doc, Some("screen.root"), None, Some("dtcg")).expect("dtcg subtree");
    let dtcg_text = dtcg_report.formatted.as_deref().unwrap_or("");
    assert!(!dtcg_text.contains("UnrelatedCol"));
    assert!(dtcg_text.contains("dark-surface"));
}

#[test]
fn get_variable_defs_on_instance_includes_component_and_authored_subtrees() {
    let mut doc = layered_theme_doc();
    doc.styles.insert(
        "heading.text".to_owned(),
        SharedStyle {
            name: "Heading".to_owned(),
            kind: SharedStyleKind::Text,
            paints: Vec::new(),
            text_style: Some(TextStyle {
                font: FontSpec::default(),
                font_size: 20.0,
                color: None,
                color_token: Some("$Semantic.fg".to_owned()),
                ..Default::default()
            }),
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );

    let comp_id = NodeId::new("comp.card");
    let comp_label_id = NodeId::new("comp.card.label");
    let inst_id = NodeId::new("inst.card");
    let slot_fill_id = NodeId::new("inst.card.slot-fill");

    doc.nodes.insert(
        comp_id.clone(),
        NodeRecord {
            id: comp_id.clone(),
            children: vec![comp_label_id.clone()],
            kind: NodeKind::Component,
            name: "Card".to_owned(),
            pinned_modes: BTreeMap::from([("Semantic".to_owned(), "dark".to_owned())]),
            fills: vec![Paint {
                kind: PaintKind::Solid {
                    color: hex("#000000"),
                    token_ref: Some("$Semantic.surface".to_owned()),
                },
                ..Default::default()
            }],
            strokes: vec![Stroke {
                paint: Paint {
                    kind: PaintKind::Solid {
                        color: hex("#000000"),
                        token_ref: Some("$Semantic.border".to_owned()),
                    },
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    doc.nodes.insert(
        comp_label_id.clone(),
        NodeRecord {
            id: comp_label_id.clone(),
            parent: Some(comp_id.clone()),
            kind: NodeKind::Text,
            name: "Label".to_owned(),
            text: Some(TextData {
                content: "Card".to_owned(),
                default_style: TextStyle {
                    color_token: Some("$Semantic.fg".to_owned()),
                    ..Default::default()
                },
                ..Default::default()
            }),
            style_refs: BTreeMap::from([("text".to_owned(), "heading.text".to_owned())]),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        slot_fill_id.clone(),
        NodeRecord {
            id: slot_fill_id.clone(),
            parent: Some(inst_id.clone()),
            kind: NodeKind::Frame,
            name: "SlotFill".to_owned(),
            fills: vec![Paint {
                kind: PaintKind::Solid {
                    color: hex("#000000"),
                    token_ref: Some("$Components.button.bg".to_owned()),
                },
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    doc.nodes.insert(
        inst_id.clone(),
        NodeRecord {
            id: inst_id.clone(),
            children: vec![slot_fill_id.clone()],
            kind: NodeKind::Instance,
            name: "CardInstance".to_owned(),
            component_id: Some(comp_id),
            fills: vec![Paint {
                kind: PaintKind::Solid {
                    color: hex("#000000"),
                    token_ref: Some("$Semantic.accent".to_owned()),
                },
                ..Default::default()
            }],
            ..Default::default()
        },
    );

    let report = get_variable_defs(&doc, Some("inst.card"), None, None).expect("instance defs");
    assert_eq!(
        report.active_modes.get("Semantic").map(String::as_str),
        Some("dark")
    );
    assert_eq!(
        report.values.get("Semantic.accent"),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );
    assert_eq!(
        report.values.get("Semantic.border"),
        Some(&VariableValue::Color(hex("#334155")))
    );
    assert_eq!(
        report.values.get("Semantic.fg"),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
    assert_eq!(
        report.values.get("Components.button.bg"),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );
    assert_eq!(
        report
            .styles
            .get("heading.text")
            .and_then(|s| s.text_style.as_ref())
            .and_then(|ts| ts.color),
        Some(hex("#f8fafc"))
    );

    let inst_occ = OccurrenceId::new("inst.card");
    let comp_label_occ = inst_occ.child("comp.card.label");
    let slot_fill_occ = OccurrenceId::new("inst.card.slot-fill");

    assert_eq!(
        report
            .bindings
            .get(&inst_occ)
            .and_then(|m| m.get("fills[0].color")),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );
    assert_eq!(
        report
            .bindings
            .get(&inst_occ)
            .and_then(|m| m.get("strokes[0].color")),
        Some(&VariableValue::Color(hex("#334155")))
    );
    assert_eq!(
        report
            .bindings
            .get(&comp_label_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
    assert_eq!(
        report
            .bindings
            .get(&slot_fill_occ)
            .and_then(|m| m.get("fills[0].color")),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );
}

#[test]
fn resolve_document_bindings_with_limits_respects_custom_max_nodes() {
    let doc = nested_instance_limits_doc();

    let (default_tokens, default_bindings) =
        resolve_document_bindings(&doc, None).expect("default bindings");
    let (with_default_tokens, with_default_bindings) =
        resolve_document_bindings_with_limits(&doc, None, &DesignLimits::default())
            .expect("bindings with default limits");
    assert_eq!(with_default_tokens, default_tokens);
    assert_eq!(with_default_bindings, default_bindings);

    let inst_occ = OccurrenceId::new("inst.outer");
    let nested_occ = inst_occ.child("comp.outer.nested");
    let inner_label_occ = nested_occ.child("comp.inner.label");
    assert_eq!(
        with_default_bindings
            .node_values
            .get(&inst_occ)
            .and_then(|m| m.get("fills[0].color")),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
    assert_eq!(
        with_default_bindings
            .node_values
            .get(&nested_occ)
            .and_then(|m| m.get("fills[0].color")),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );
    assert_eq!(
        with_default_bindings
            .node_values
            .get(&inner_label_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#0f172a")))
    );

    let capped_limits = DesignLimits {
        max_nodes: 1,
        ..DesignLimits::default()
    };
    let (capped_tokens, capped_bindings) =
        resolve_document_bindings_with_limits(&doc, None, &capped_limits)
            .expect("bindings with max_nodes=1");
    assert_eq!(capped_tokens, default_tokens);
    assert_eq!(
        capped_bindings
            .node_values
            .get(&inst_occ)
            .and_then(|m| m.get("fills[0].color")),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
    assert!(
        !capped_bindings.node_values.contains_key(&nested_occ),
        "max_nodes=1 must stop before nested instance child"
    );
    assert!(
        !capped_bindings.node_values.contains_key(&inner_label_occ),
        "max_nodes=1 must stop before deep inner label"
    );

    let zero_limits = DesignLimits {
        max_nodes: 0,
        ..DesignLimits::default()
    };
    let (zero_tokens, zero_bindings) =
        resolve_document_bindings_with_limits(&doc, None, &zero_limits)
            .expect("bindings with max_nodes=0 clamp to 1");
    assert_eq!(zero_tokens, capped_tokens);
    assert_eq!(zero_bindings, capped_bindings);

    // Upper ceiling check: 17-level binary component DAG has 2^18 - 1 = 262,143 visits
    // (> HARD_MAX_NODES = 100,000), proving `usize::MAX` clamps to `HARD_MAX_NODES`.
    let mut dag_doc = AkDesignDocument::default();
    let (col_k, col) = make_collection(
        "Theme",
        "light",
        vec![("light", "Light")],
        vec![make_var(
            "bg",
            VariableType::Color,
            vec![("light", VariableValue::Color(hex("#112233")))],
            None,
        )],
    );
    dag_doc.collections.insert(col_k, col);
    for level in 0..=17usize {
        let comp_id = NodeId::new(format!("c{level}"));
        let mut comp = NodeRecord {
            id: comp_id.clone(),
            kind: NodeKind::Component,
            name: format!("C{level}"),
            ..NodeRecord::default()
        };
        if level < 17 {
            for branch in ['a', 'b'] {
                let child_id = NodeId::new(format!("i{level}{branch}"));
                let child = NodeRecord {
                    id: child_id.clone(),
                    kind: NodeKind::Instance,
                    name: "I".to_owned(),
                    component_id: Some(NodeId::new(format!("c{}", level + 1))),
                    ..NodeRecord::default()
                };
                comp.children.push(child_id.clone());
                dag_doc.nodes.insert(child_id, child);
            }
        } else {
            comp.variable_bindings
                .fields
                .insert("fills[0].color".to_owned(), "$Theme.bg".to_owned());
        }
        dag_doc.nodes.insert(comp_id, comp);
    }
    let root_inst = NodeRecord {
        id: NodeId::new("root.inst"),
        kind: NodeKind::Instance,
        name: "Root".to_owned(),
        component_id: Some(NodeId::new("c0")),
        ..NodeRecord::default()
    };
    dag_doc.nodes.insert(root_inst.id.clone(), root_inst);

    let hard_limits = DesignLimits {
        max_nodes: HARD_MAX_NODES,
        ..DesignLimits::default()
    };
    let over_limits = DesignLimits {
        max_nodes: usize::MAX,
        ..DesignLimits::default()
    };
    let (_, hard_bindings) = resolve_document_bindings_with_limits(&dag_doc, None, &hard_limits)
        .expect("bindings at HARD_MAX_NODES");
    let (_, over_bindings) = resolve_document_bindings_with_limits(&dag_doc, None, &over_limits)
        .expect("bindings above HARD_MAX_NODES must clamp");
    assert_eq!(over_bindings, hard_bindings);
    let root_leaf_count = over_bindings
        .node_values
        .keys()
        .filter(|occ| occ.as_str().starts_with("root.inst/"))
        .count();
    assert!(
        root_leaf_count > 0 && root_leaf_count < (1usize << 17),
        "clamped traversal must stop at HARD_MAX_NODES, got {root_leaf_count} leaves"
    );
}
