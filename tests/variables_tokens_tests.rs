#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use akort_design::error::ErrorCode;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, Effect, EffectKind, FontSpec, GradientStop, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Paint, PaintKind, SharedStyle, SharedStyleKind, Stroke, TextData,
    TextStyle, ThemeOverlay, Transform2D, VariableBindings, VariableCollection, VariableDef,
    VariableMode, VariableType, VariableValue,
};
use akort_design::limits::DEFAULT_MAX_MATRIX;
use akort_design::variables::{
    MAX_ALIAS_HOPS, TokenExportFormat, effective_modes_for_node, enumerate_mode_matrices,
    export_tokens, get_variable_defs, get_variable_defs_mcp, merge_theme_overlays,
    parse_token_override_value, resolve_document_bindings, resolve_node_value,
    resolve_shared_style, resolve_tokens,
};

fn hex(s: &str) -> ColorRgba {
    ColorRgba::from_hex(s).expect("valid hex color")
}

fn make_var(
    name: &str,
    var_type: VariableType,
    modes: Vec<(&str, VariableValue)>,
    description: Option<&str>,
) -> (String, VariableDef) {
    let values_by_mode = modes
        .into_iter()
        .map(|(m, v)| (m.to_owned(), v))
        .collect::<BTreeMap<_, _>>();
    (
        name.to_owned(),
        VariableDef {
            name: name.to_owned(),
            var_type,
            values_by_mode,
            description: description.map(str::to_owned),
        },
    )
}

fn make_collection(
    name: &str,
    default_mode: &str,
    modes: Vec<(&str, &str)>,
    vars: Vec<(String, VariableDef)>,
) -> (String, VariableCollection) {
    (
        name.to_owned(),
        VariableCollection {
            name: name.to_owned(),
            default_mode: default_mode.to_owned(),
            modes: modes
                .into_iter()
                .map(|(id, label)| VariableMode {
                    id: id.to_owned(),
                    name: label.to_owned(),
                })
                .collect(),
            variables: vars.into_iter().collect(),
        },
    )
}

fn layered_theme_doc() -> AkDesignDocument {
    let primitives = make_collection(
        "Primitives",
        "base",
        vec![("base", "Base")],
        vec![
            make_var(
                "blue-500",
                VariableType::Color,
                vec![("base", VariableValue::Color(hex("#3b82f6")))],
                None,
            ),
            make_var(
                "blue-300",
                VariableType::Color,
                vec![("base", VariableValue::Color(hex("#93c5fd")))],
                None,
            ),
            make_var(
                "slate-50",
                VariableType::Color,
                vec![("base", VariableValue::Color(hex("#f8fafc")))],
                None,
            ),
            make_var(
                "slate-900",
                VariableType::Color,
                vec![("base", VariableValue::Color(hex("#0f172a")))],
                None,
            ),
            make_var(
                "slate-700",
                VariableType::Color,
                vec![("base", VariableValue::Color(hex("#334155")))],
                None,
            ),
            make_var(
                "white",
                VariableType::Color,
                vec![("base", VariableValue::Color(hex("#ffffff")))],
                None,
            ),
            make_var(
                "space-4",
                VariableType::Float,
                vec![("base", VariableValue::Float(16.0))],
                None,
            ),
        ],
    );

    let semantic = make_collection(
        "Semantic",
        "light",
        vec![("light", "Light"), ("dark", "Dark")],
        vec![
            make_var(
                "surface",
                VariableType::Color,
                vec![
                    (
                        "light",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "slate-50".to_owned(),
                        },
                    ),
                    (
                        "dark",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "slate-900".to_owned(),
                        },
                    ),
                ],
                Some("Surface background"),
            ),
            make_var(
                "fg",
                VariableType::Color,
                vec![
                    (
                        "light",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "slate-900".to_owned(),
                        },
                    ),
                    (
                        "dark",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "slate-50".to_owned(),
                        },
                    ),
                ],
                None,
            ),
            make_var(
                "border",
                VariableType::Color,
                vec![
                    (
                        "light",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "slate-700".to_owned(),
                        },
                    ),
                    (
                        "dark",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "slate-700".to_owned(),
                        },
                    ),
                ],
                None,
            ),
            make_var(
                "accent",
                VariableType::Color,
                vec![
                    (
                        "light",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "blue-500".to_owned(),
                        },
                    ),
                    (
                        "dark",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "blue-300".to_owned(),
                        },
                    ),
                ],
                None,
            ),
            make_var(
                "gap",
                VariableType::Float,
                vec![
                    (
                        "light",
                        VariableValue::Alias {
                            collection: "Primitives".to_owned(),
                            name: "space-4".to_owned(),
                        },
                    ),
                    ("dark", VariableValue::Float(12.0)),
                ],
                None,
            ),
        ],
    );

    let component = make_collection(
        "Components",
        "default",
        vec![("default", "Default")],
        vec![
            make_var(
                "button.bg",
                VariableType::Color,
                vec![(
                    "default",
                    VariableValue::Alias {
                        collection: "Semantic".to_owned(),
                        name: "accent".to_owned(),
                    },
                )],
                None,
            ),
            make_var(
                "card.bg",
                VariableType::Color,
                vec![(
                    "default",
                    VariableValue::Alias {
                        collection: "Semantic".to_owned(),
                        name: "surface".to_owned(),
                    },
                )],
                None,
            ),
        ],
    );

    AkDesignDocument {
        name: "LayeredTheme".to_owned(),
        collections: BTreeMap::from([primitives, semantic, component]),
        ..Default::default()
    }
}

fn golden_doc() -> AkDesignDocument {
    let colors = make_collection(
        "Colors",
        "light",
        vec![("light", "Light"), ("dark", "Dark")],
        vec![
            make_var(
                "bg",
                VariableType::Color,
                vec![
                    ("light", VariableValue::Color(hex("#ffffff"))),
                    ("dark", VariableValue::Color(hex("#0f172a"))),
                ],
                Some("App background"),
            ),
            make_var(
                "brand.primary",
                VariableType::Color,
                vec![
                    ("light", VariableValue::Color(hex("#3b82f6"))),
                    ("dark", VariableValue::Color(hex("#60a5fa"))),
                ],
                None,
            ),
        ],
    );

    let metrics = make_collection(
        "Metrics",
        "default",
        vec![("default", "Default")],
        vec![
            make_var(
                "opacity.muted",
                VariableType::Float,
                vec![("default", VariableValue::Float(0.5))],
                None,
            ),
            make_var(
                "radius.md",
                VariableType::Float,
                vec![("default", VariableValue::Float(8.0))],
                Some("Card corner radius"),
            ),
            make_var(
                "space.lg",
                VariableType::Float,
                vec![("default", VariableValue::Float(16.0))],
                None,
            ),
            make_var(
                "font.family",
                VariableType::String,
                vec![("default", VariableValue::String("Inter".to_owned()))],
                None,
            ),
            make_var(
                "feature.enabled",
                VariableType::Boolean,
                vec![("default", VariableValue::Boolean(true))],
                None,
            ),
        ],
    );

    AkDesignDocument {
        name: "GoldenTokens".to_owned(),
        collections: BTreeMap::from([colors, metrics]),
        ..Default::default()
    }
}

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
fn theme_overlay_base_overrides_cascade_through_semantic_aliases() {
    let doc = layered_theme_doc();
    let file_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Semantic".to_owned(), "light".to_owned())]),
        token_overrides: BTreeMap::from([
            (
                "Primitives.slate-50".to_owned(),
                parse_token_override_value("#fffbeb", Some(VariableType::Color)).expect("color"),
            ),
            (
                "Primitives/slate-900".to_owned(),
                parse_token_override_value("#1c1917", Some(VariableType::Color)).expect("color"),
            ),
        ]),
        theme_file: Some("themes/warm.toml".to_owned()),
    };
    let cli_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([
            (
                "blue-500".to_owned(),
                parse_token_override_value("#ea580c", None).expect("auto color"),
            ),
            (
                "Primitives.space-4".to_owned(),
                parse_token_override_value("24px", Some(VariableType::Float)).expect("float"),
            ),
        ]),
        ..Default::default()
    };

    let merged = merge_theme_overlays(&[file_overlay, cli_overlay]);
    let resolved = resolve_tokens(&doc, Some(&merged)).expect("resolve with merged overlay");

    assert_eq!(
        resolved.values.get("Semantic.surface"),
        Some(&VariableValue::Color(hex("#fffbeb")))
    );
    assert_eq!(
        resolved.values.get("Components.card.bg"),
        Some(&VariableValue::Color(hex("#fffbeb")))
    );
    assert_eq!(
        resolved.values.get("Semantic.fg"),
        Some(&VariableValue::Color(hex("#1c1917")))
    );
    assert_eq!(
        resolved.values.get("Semantic.accent"),
        Some(&VariableValue::Color(hex("#ea580c")))
    );
    assert_eq!(
        resolved.values.get("Components.button.bg"),
        Some(&VariableValue::Color(hex("#ea580c")))
    );
    assert_eq!(
        resolved.values.get("Semantic.gap"),
        Some(&VariableValue::Float(24.0))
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
fn shared_styles_and_get_variable_defs_subtree_and_mcp() {
    let mut doc = layered_theme_doc();
    doc.styles.insert(
        "surface.gradient".to_owned(),
        SharedStyle {
            name: "SurfaceGradient".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::GradientLinear {
                    stops: vec![
                        GradientStop {
                            position: 0.0,
                            color: hex("#000000"),
                            token_ref: Some("$Semantic.surface".to_owned()),
                        },
                        GradientStop {
                            position: 1.0,
                            color: hex("#000000"),
                            token_ref: Some("$Components.button.bg".to_owned()),
                        },
                    ],
                    transform: Transform2D::identity(),
                },
                ..Default::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );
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
        },
    );
    doc.styles.insert(
        "elevation.card".to_owned(),
        SharedStyle {
            name: "CardElevation".to_owned(),
            kind: SharedStyleKind::Effect,
            paints: Vec::new(),
            text_style: None,
            effects: vec![Effect {
                visible: true,
                blend_mode: Default::default(),
                kind: EffectKind::DropShadow {
                    color: hex("#00000040"),
                    offset_x: 0.0,
                    offset_y: 4.0,
                    radius: 12.0,
                    spread: 0.0,
                    show_shadow_behind_node: false,
                },
            }],
        },
    );

    let root_id = NodeId::new("card.root");
    let title_id = NodeId::new("card.title");
    doc.nodes.insert(
        root_id.clone(),
        NodeRecord {
            id: root_id.clone(),
            children: vec![title_id.clone()],
            kind: NodeKind::Frame,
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
            style_refs: BTreeMap::from([
                ("fill".to_owned(), "surface.gradient".to_owned()),
                ("effect".to_owned(), "elevation.card".to_owned()),
            ]),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        title_id.clone(),
        NodeRecord {
            id: title_id.clone(),
            parent: Some(root_id.clone()),
            kind: NodeKind::Text,
            name: "Title".to_owned(),
            text: Some(TextData {
                content: "Hello".to_owned(),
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

    let resolved_style =
        resolve_shared_style(&doc, "heading.text", None, None).expect("resolve style");
    assert_eq!(
        resolved_style.text_style.and_then(|t| t.color),
        Some(hex("#0f172a"))
    );

    let full = get_variable_defs(&doc, None, None, None).expect("full defs");
    assert_eq!(full.styles.len(), 3);
    assert!(full.values.contains_key("Semantic.surface"));

    let sub = get_variable_defs(&doc, Some("card.root"), None, Some("css")).expect("sub defs");
    assert_eq!(sub.node_id.as_deref(), Some("card.root"));
    assert_eq!(
        sub.active_modes.get("Semantic").map(String::as_str),
        Some("dark")
    );
    assert_eq!(
        sub.values.get("Semantic.surface"),
        Some(&VariableValue::Color(hex("#0f172a")))
    );
    assert_eq!(
        sub.values.get("Semantic.fg"),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
    assert_eq!(
        sub.values.get("Components.button.bg"),
        Some(&VariableValue::Color(hex("#93c5fd")))
    );
    assert!(!sub.values.contains_key("Semantic.gap"));
    assert_eq!(sub.styles.len(), 3);
    assert!(sub.formatted.as_deref().unwrap_or("").contains(":root {"));

    let mcp = get_variable_defs_mcp(&doc, Some("card.root"), None, Some("json"))
        .expect("mcp variable defs");
    assert!(!mcp.is_error());
    assert!(mcp.has_text_content());
    assert_eq!(mcp.structured_content()["node_id"], "card.root");
}

#[test]
fn deterministic_golden_exports_all_formats() {
    let doc = golden_doc();
    let resolved = resolve_tokens(&doc, None).expect("resolve golden doc");

    let json = export_tokens(&doc, &resolved, TokenExportFormat::Json).expect("json");
    assert_eq!(
        json,
        concat!(
            "{\n",
            "  \"active_modes\": {\n",
            "    \"Colors\": \"light\",\n",
            "    \"Metrics\": \"default\"\n",
            "  },\n",
            "  \"collections\": {\n",
            "    \"Colors\": {\n",
            "      \"active_mode\": \"light\",\n",
            "      \"default_mode\": \"light\",\n",
            "      \"modes\": [\n",
            "        \"dark\",\n",
            "        \"light\"\n",
            "      ],\n",
            "      \"name\": \"Colors\"\n",
            "    },\n",
            "    \"Metrics\": {\n",
            "      \"active_mode\": \"default\",\n",
            "      \"default_mode\": \"default\",\n",
            "      \"modes\": [\n",
            "        \"default\"\n",
            "      ],\n",
            "      \"name\": \"Metrics\"\n",
            "    }\n",
            "  },\n",
            "  \"values\": {\n",
            "    \"Colors.bg\": \"#ffffff\",\n",
            "    \"Colors.brand.primary\": \"#3b82f6\",\n",
            "    \"Metrics.feature.enabled\": true,\n",
            "    \"Metrics.font.family\": \"Inter\",\n",
            "    \"Metrics.opacity.muted\": 0.5,\n",
            "    \"Metrics.radius.md\": 8.0,\n",
            "    \"Metrics.space.lg\": 16.0\n",
            "  }\n",
            "}\n"
        )
    );

    let css = export_tokens(&doc, &resolved, TokenExportFormat::Css).expect("css");
    assert_eq!(
        css,
        concat!(
            ":root {\n",
            "  --colors-bg: #ffffff;\n",
            "  --colors-brand-primary: #3b82f6;\n",
            "  --metrics-feature-enabled: true;\n",
            "  --metrics-font-family: \"Inter\";\n",
            "  --metrics-opacity-muted: 0.5;\n",
            "  --metrics-radius-md: 8px;\n",
            "  --metrics-space-lg: 16px;\n",
            "}\n",
            "\n",
            "[data-mode-colors=\"dark\"] {\n",
            "  --colors-bg: #0f172a;\n",
            "  --colors-brand-primary: #60a5fa;\n",
            "}\n"
        )
    );

    let tailwind = export_tokens(&doc, &resolved, TokenExportFormat::Tailwind).expect("tailwind");
    assert_eq!(
        tailwind,
        concat!(
            "@theme {\n",
            "  --color-bg: #ffffff;\n",
            "  --color-brand-primary: #3b82f6;\n",
            "  --font-metrics-font-family: Inter;\n",
            "  --metrics-feature-enabled: true;\n",
            "  --metrics-opacity-muted: 0.5;\n",
            "  --radius-metrics-radius-md: 8px;\n",
            "  --spacing-metrics-space-lg: 16px;\n",
            "}\n"
        )
    );

    let dtcg = export_tokens(&doc, &resolved, TokenExportFormat::Dtcg).expect("dtcg");
    assert_eq!(
        dtcg,
        concat!(
            "{\n",
            "  \"$extensions\": {\n",
            "    \"com.akort.design\": {\n",
            "      \"activeModes\": {\n",
            "        \"Colors\": \"light\",\n",
            "        \"Metrics\": \"default\"\n",
            "      }\n",
            "    }\n",
            "  },\n",
            "  \"Colors\": {\n",
            "    \"bg\": {\n",
            "      \"$description\": \"App background\",\n",
            "      \"$type\": \"color\",\n",
            "      \"$value\": {\n",
            "        \"colorSpace\": \"srgb\",\n",
            "        \"components\": [\n",
            "          1.0,\n",
            "          1.0,\n",
            "          1.0\n",
            "        ],\n",
            "        \"hex\": \"#ffffff\"\n",
            "      }\n",
            "    },\n",
            "    \"brand\": {\n",
            "      \"primary\": {\n",
            "        \"$type\": \"color\",\n",
            "        \"$value\": {\n",
            "          \"colorSpace\": \"srgb\",\n",
            "          \"components\": [\n",
            "            0.2314,\n",
            "            0.5098,\n",
            "            0.9647\n",
            "          ],\n",
            "          \"hex\": \"#3b82f6\"\n",
            "        }\n",
            "      }\n",
            "    }\n",
            "  },\n",
            "  \"Metrics\": {\n",
            "    \"feature\": {\n",
            "      \"enabled\": {\n",
            "        \"$type\": \"boolean\",\n",
            "        \"$value\": true\n",
            "      }\n",
            "    },\n",
            "    \"font\": {\n",
            "      \"family\": {\n",
            "        \"$type\": \"string\",\n",
            "        \"$value\": \"Inter\"\n",
            "      }\n",
            "    },\n",
            "    \"opacity\": {\n",
            "      \"muted\": {\n",
            "        \"$type\": \"number\",\n",
            "        \"$value\": 0.5\n",
            "      }\n",
            "    },\n",
            "    \"radius\": {\n",
            "      \"md\": {\n",
            "        \"$description\": \"Card corner radius\",\n",
            "        \"$type\": \"dimension\",\n",
            "        \"$value\": {\n",
            "          \"unit\": \"px\",\n",
            "          \"value\": 8.0\n",
            "        }\n",
            "      }\n",
            "    },\n",
            "    \"space\": {\n",
            "      \"lg\": {\n",
            "        \"$type\": \"dimension\",\n",
            "        \"$value\": {\n",
            "          \"unit\": \"px\",\n",
            "          \"value\": 16.0\n",
            "        }\n",
            "      }\n",
            "    }\n",
            "  }\n",
            "}\n"
        )
    );

    let gpui = export_tokens(&doc, &resolved, TokenExportFormat::Gpui).expect("gpui");
    assert_eq!(
        gpui,
        concat!(
            "// Generated by akort-design. Do not edit by hand.\n",
            "pub const COLORS_BG: u32 = 0xFFFFFFFF;\n",
            "pub const COLORS_BRAND_PRIMARY: u32 = 0x3B82F6FF;\n",
            "pub const METRICS_FEATURE_ENABLED: bool = true;\n",
            "pub const METRICS_FONT_FAMILY: &str = \"Inter\";\n",
            "pub const METRICS_OPACITY_MUTED: f32 = 0.5;\n",
            "pub const METRICS_RADIUS_MD: f32 = 8.0;\n",
            "pub const METRICS_SPACE_LG: f32 = 16.0;\n"
        )
    );

    assert_eq!(
        TokenExportFormat::parse("W3C-DTCG").expect("dtcg alias"),
        TokenExportFormat::Dtcg
    );
    assert!(TokenExportFormat::parse("sass").is_err());
}
