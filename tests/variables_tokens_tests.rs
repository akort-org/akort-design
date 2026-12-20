#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use akort_design::error::ErrorCode;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, Effect, EffectKind, ExpandedInstance, FontSpec, GradientStop,
    NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, SharedStyle,
    SharedStyleKind, Stroke, TextData, TextStyle, ThemeOverlay, Transform2D, VariableBindings,
    VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::limits::DEFAULT_MAX_MATRIX;
use akort_design::scene::expand_scene;
use akort_design::variables::{
    MAX_ALIAS_HOPS, TokenExportFormat, effective_modes_for_node, enumerate_mode_matrices,
    export_tokens, export_tokens_with_overlay, get_variable_defs, get_variable_defs_mcp,
    merge_theme_overlays, merge_theme_overlays_for_doc, parse_token_override_value,
    resolve_document_bindings, resolve_node_value, resolve_shared_style, resolve_tokens,
    resolve_view_bindings, tailwind_css_var_name,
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
            "        \"$extensions\": {\n",
            "          \"com.akort.design\": {\n",
            "            \"rawType\": \"boolean\",\n",
            "            \"value\": true\n",
            "          }\n",
            "        }\n",
            "      }\n",
            "    },\n",
            "    \"font\": {\n",
            "      \"family\": {\n",
            "        \"$type\": \"fontFamily\",\n",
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

#[test]
fn resolve_view_bindings_and_document_bindings_preserve_per_occurrence_modes_and_styles() {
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
                color_token: Some("Semantic.fg".to_owned()),
                ..Default::default()
            }),
            effects: Vec::new(),
        },
    );

    let comp_id = NodeId::new("comp.card");
    let label_id = NodeId::new("comp.card.label");
    let inst_light_id = NodeId::new("inst.light");
    let inst_dark_id = NodeId::new("inst.dark");

    let label_node = NodeRecord {
        id: label_id.clone(),
        parent: Some(comp_id.clone()),
        kind: NodeKind::Text,
        name: "Label".to_owned(),
        text: Some(TextData {
            content: "Card".to_owned(),
            default_style: TextStyle {
                color_token: Some("Semantic.fg".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        }),
        style_refs: BTreeMap::from([("text".to_owned(), "heading.text".to_owned())]),
        ..Default::default()
    };
    let comp_node = NodeRecord {
        id: comp_id.clone(),
        children: vec![label_id.clone()],
        kind: NodeKind::Component,
        name: "Card".to_owned(),
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: hex("#000000"),
                token_ref: Some("Semantic.surface".to_owned()),
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let inst_light_node = NodeRecord {
        id: inst_light_id.clone(),
        kind: NodeKind::Instance,
        name: "LightCard".to_owned(),
        component_id: Some(comp_id.clone()),
        pinned_modes: BTreeMap::from([("Semantic".to_owned(), "light".to_owned())]),
        ..Default::default()
    };
    let inst_dark_node = NodeRecord {
        id: inst_dark_id.clone(),
        kind: NodeKind::Instance,
        name: "DarkCard".to_owned(),
        component_id: Some(comp_id.clone()),
        pinned_modes: BTreeMap::from([("Semantic".to_owned(), "dark".to_owned())]),
        ..Default::default()
    };

    doc.nodes.insert(comp_id.clone(), comp_node);
    doc.nodes.insert(label_id.clone(), label_node.clone());
    doc.nodes
        .insert(inst_light_id.clone(), inst_light_node.clone());
    doc.nodes
        .insert(inst_dark_id.clone(), inst_dark_node.clone());

    // 1. Document-level binding resolution walks component instances under distinct OccurrenceIds.
    let (_, doc_bindings) = resolve_document_bindings(&doc, None).expect("doc bindings");
    let light_label_occ = OccurrenceId::new("inst.light").child("comp.card.label");
    let dark_label_occ = OccurrenceId::new("inst.dark").child("comp.card.label");

    assert_eq!(
        doc_bindings
            .node_values
            .get(&light_label_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#0f172a")))
    );
    assert_eq!(
        doc_bindings
            .node_values
            .get(&dark_label_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );

    let light_style = doc_bindings
        .resolved_styles
        .get(&light_label_occ)
        .and_then(|m| m.get("text"))
        .expect("light resolved style snapshot");
    assert_eq!(light_style.style_name, "Heading");
    assert_eq!(light_style.style_kind, "text");
    assert_eq!(
        light_style.text_style.as_ref().and_then(|ts| ts.color),
        Some(hex("#0f172a"))
    );
    assert_eq!(
        light_style.resolved_tokens.get("Semantic.fg"),
        Some(&VariableValue::Color(hex("#0f172a")))
    );

    let dark_style = doc_bindings
        .resolved_styles
        .get(&dark_label_occ)
        .and_then(|m| m.get("text"))
        .expect("dark resolved style snapshot");
    assert_eq!(
        dark_style.text_style.as_ref().and_then(|ts| ts.color),
        Some(hex("#f8fafc"))
    );
    assert_eq!(
        dark_style.resolved_tokens.get("Semantic.fg"),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );

    // 2. View-level binding resolution honors ExpandedInstance parent chains directly.
    let light_root_occ = OccurrenceId::new("inst.light");
    let dark_root_occ = OccurrenceId::new("inst.dark");
    let mut instances = BTreeMap::new();
    instances.insert(
        light_root_occ.clone(),
        ExpandedInstance {
            occurrence_id: light_root_occ.clone(),
            source_node_id: inst_light_id,
            component_id: Some(comp_id.clone()),
            parent: None,
            children: vec![light_label_occ.clone()],
            effective_node: inst_light_node,
        },
    );
    instances.insert(
        light_label_occ.clone(),
        ExpandedInstance {
            occurrence_id: light_label_occ.clone(),
            source_node_id: label_id.clone(),
            component_id: None,
            parent: Some(light_root_occ),
            children: Vec::new(),
            effective_node: label_node.clone(),
        },
    );
    instances.insert(
        dark_root_occ.clone(),
        ExpandedInstance {
            occurrence_id: dark_root_occ.clone(),
            source_node_id: inst_dark_id,
            component_id: Some(comp_id),
            parent: None,
            children: vec![dark_label_occ.clone()],
            effective_node: inst_dark_node,
        },
    );
    instances.insert(
        dark_label_occ.clone(),
        ExpandedInstance {
            occurrence_id: dark_label_occ.clone(),
            source_node_id: label_id,
            component_id: None,
            parent: Some(dark_root_occ),
            children: Vec::new(),
            effective_node: label_node,
        },
    );

    let (_, view_bindings) = resolve_view_bindings(&doc, &instances, None).expect("view bindings");
    assert_eq!(
        view_bindings
            .node_values
            .get(&light_label_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#0f172a")))
    );
    assert_eq!(
        view_bindings
            .node_values
            .get(&dark_label_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
    assert_eq!(
        view_bindings
            .resolved_styles
            .get(&dark_label_occ)
            .and_then(|m| m.get("text"))
            .and_then(|s| s.text_style.as_ref())
            .and_then(|ts| ts.color),
        Some(hex("#f8fafc"))
    );
}

#[test]
fn merge_theme_overlays_normalizes_dot_and_slash_keys() {
    let doc = layered_theme_doc();
    let base_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "Primitives/slate-50".to_owned(),
            VariableValue::Color(hex("#111111")),
        )]),
        ..Default::default()
    };
    let cli_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "Primitives.slate-50".to_owned(),
            VariableValue::Color(hex("#222222")),
        )]),
        ..Default::default()
    };

    let merged = merge_theme_overlays(&[base_overlay, cli_overlay]);
    assert_eq!(merged.token_overrides.len(), 1);
    assert!(merged.token_overrides.contains_key("Primitives.slate-50"));

    let resolved = resolve_tokens(&doc, Some(&merged)).expect("merged overlay resolves cleanly");
    assert_eq!(
        resolved.values.get("Semantic.surface"),
        Some(&VariableValue::Color(hex("#222222")))
    );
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
fn css_mode_selectors_preserve_theme_overlay_overrides() {
    let doc = golden_doc();
    let overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Colors".to_owned(), "light".to_owned())]),
        token_overrides: BTreeMap::from([(
            "Colors.brand.primary".to_owned(),
            VariableValue::Color(hex("#ff00aa")),
        )]),
        theme_file: None,
    };
    let resolved = resolve_tokens(&doc, Some(&overlay)).expect("resolve with overlay");

    for css in [
        export_tokens_with_overlay(&doc, &resolved, Some(&overlay), TokenExportFormat::Css)
            .expect("css with explicit overlay"),
        export_tokens(&doc, &resolved, TokenExportFormat::Css).expect("css with implicit overlay"),
        get_variable_defs(&doc, None, Some(&overlay), Some("css"))
            .expect("variable defs css")
            .formatted
            .expect("formatted css"),
    ] {
        assert!(
            css.contains("--colors-brand-primary: #ff00aa;"),
            "root must contain override: {css}"
        );
        assert!(
            css.contains("[data-mode-colors=\"dark\"]"),
            "non-overridden Colors.bg must still switch in dark mode: {css}"
        );
        assert!(
            css.contains("--colors-bg: #0f172a;"),
            "dark mode bg must still switch: {css}"
        );
        assert!(
            !css.contains("--colors-brand-primary: #60a5fa;"),
            "mode selector must NEVER revert --set overlay override: {css}"
        );
    }
}

#[test]
fn dtcg_export_emits_only_spec_valid_types() {
    let mut doc = golden_doc();
    if let Some(metrics) = doc.collections.get_mut("Metrics") {
        let (dur_k, dur_v) = make_var(
            "motion.duration.fast",
            VariableType::Float,
            vec![("default", VariableValue::Float(150.0))],
            None,
        );
        metrics.variables.insert(dur_k, dur_v);
        let (str_k, str_v) = make_var(
            "meta.label",
            VariableType::String,
            vec![("default", VariableValue::String("internal".to_owned()))],
            None,
        );
        metrics.variables.insert(str_k, str_v);
    }

    let resolved = resolve_tokens(&doc, None).expect("resolve");
    let dtcg = export_tokens(&doc, &resolved, TokenExportFormat::Dtcg).expect("dtcg");
    let parsed: serde_json::Value = serde_json::from_str(&dtcg).expect("valid json");

    let valid_types = [
        "color",
        "dimension",
        "fontFamily",
        "fontWeight",
        "duration",
        "cubicBezier",
        "number",
        "strokeStyle",
        "border",
        "transition",
        "shadow",
        "gradient",
        "typography",
    ];
    fn assert_valid_dtcg_types(val: &serde_json::Value, valid: &[&str]) {
        if let Some(obj) = val.as_object() {
            if let Some(ty) = obj.get("$type") {
                let s = ty.as_str().expect("$type must be string");
                assert!(
                    valid.contains(&s),
                    "nonconforming DTCG 2025.10 $type `{s}` found in {obj:?}"
                );
            }
            for child in obj.values() {
                assert_valid_dtcg_types(child, valid);
            }
        }
    }
    assert_valid_dtcg_types(&parsed, &valid_types);

    assert_eq!(parsed["Metrics"]["font"]["family"]["$type"], "fontFamily");
    assert_eq!(
        parsed["Metrics"]["motion"]["duration"]["fast"]["$type"],
        "duration"
    );
    assert_eq!(
        parsed["Metrics"]["motion"]["duration"]["fast"]["$value"]["unit"],
        "ms"
    );
    assert!(
        parsed["Metrics"]["feature"]["enabled"]
            .get("$type")
            .is_none()
    );
    assert_eq!(
        parsed["Metrics"]["feature"]["enabled"]["$extensions"]["com.akort.design"]["rawType"],
        "boolean"
    );
    assert!(parsed["Metrics"]["meta"]["label"].get("$type").is_none());
    assert_eq!(
        parsed["Metrics"]["meta"]["label"]["$extensions"]["com.akort.design"]["rawType"],
        "string"
    );

    // Verify tailwind_css_var_name aligns with export_tokens(Tailwind).
    let tw = export_tokens(&doc, &resolved, TokenExportFormat::Tailwind).expect("tailwind");
    for key in resolved.values.keys() {
        let var_name = tailwind_css_var_name(&doc, &resolved, key);
        assert!(
            tw.contains(&format!("  {var_name}:")),
            "expected `{var_name}` in Tailwind export:\n{tw}"
        );
    }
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
fn resolve_view_bindings_applies_component_root_pinned_modes_without_clobbering_child_pins() {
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
        },
    );

    let page_id = NodeId::new("page.main");
    let comp_id = NodeId::new("comp.card");
    let label_id = NodeId::new("comp.card.label");
    let override_label_id = NodeId::new("comp.card.override_label");
    let inst_id = NodeId::new("inst.card");

    doc.nodes.insert(
        comp_id.clone(),
        NodeRecord {
            id: comp_id.clone(),
            children: vec![label_id.clone(), override_label_id.clone()],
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
            ..Default::default()
        },
    );
    doc.nodes.insert(
        label_id.clone(),
        NodeRecord {
            id: label_id.clone(),
            parent: Some(comp_id.clone()),
            kind: NodeKind::Text,
            name: "Label".to_owned(),
            text: Some(TextData {
                content: "Inherits dark".to_owned(),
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
        override_label_id.clone(),
        NodeRecord {
            id: override_label_id.clone(),
            parent: Some(comp_id.clone()),
            kind: NodeKind::Text,
            name: "OverrideLabel".to_owned(),
            pinned_modes: BTreeMap::from([("Semantic".to_owned(), "light".to_owned())]),
            text: Some(TextData {
                content: "Overrides light".to_owned(),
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
        inst_id.clone(),
        NodeRecord {
            id: inst_id.clone(),
            kind: NodeKind::Instance,
            name: "CardInstance".to_owned(),
            component_id: Some(comp_id.clone()),
            ..Default::default()
        },
    );
    doc.pages.push(PageMeta {
        id: page_id.clone(),
        name: "Main".to_owned(),
        background: None,
        root_children: vec![inst_id.clone()],
    });

    let instances = expand_scene(&doc, &page_id).expect("expand scene");
    let inst_occ = OccurrenceId::new("inst.card");
    let label_occ = inst_occ.child("comp.card.label");
    let override_occ = inst_occ.child("comp.card.override_label");

    assert_eq!(
        instances[&label_occ].component_id.as_ref(),
        Some(&comp_id),
        "expand_scene stamps component_id onto non-instance descendants"
    );
    assert_eq!(
        instances[&override_occ].component_id.as_ref(),
        Some(&comp_id)
    );

    let (_, doc_bindings) = resolve_document_bindings(&doc, None).expect("doc bindings");
    let (_, view_bindings) = resolve_view_bindings(&doc, &instances, None).expect("view bindings");

    for occ in [&inst_occ, &label_occ, &override_occ] {
        assert_eq!(
            view_bindings.node_values.get(occ),
            doc_bindings.node_values.get(occ),
            "node_values mismatch for `{occ}`"
        );
        assert_eq!(
            view_bindings.resolved_styles.get(occ),
            doc_bindings.resolved_styles.get(occ),
            "resolved_styles mismatch for `{occ}`"
        );
    }

    assert_eq!(
        view_bindings
            .node_values
            .get(&inst_occ)
            .and_then(|m| m.get("fills[0].color")),
        Some(&VariableValue::Color(hex("#0f172a")))
    );
    assert_eq!(
        view_bindings
            .node_values
            .get(&label_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#f8fafc")))
    );
    assert_eq!(
        view_bindings
            .node_values
            .get(&override_occ)
            .and_then(|m| m.get("text.color")),
        Some(&VariableValue::Color(hex("#0f172a")))
    );
}

fn multi_axis_alias_doc() -> AkDesignDocument {
    let palette = make_collection(
        "Palette",
        "light",
        vec![("light", "Light"), ("dark", "Dark")],
        vec![
            make_var(
                "a",
                VariableType::Color,
                vec![
                    ("light", VariableValue::Color(hex("#111111"))),
                    ("dark", VariableValue::Color(hex("#222222"))),
                ],
                None,
            ),
            make_var(
                "b",
                VariableType::Color,
                vec![
                    ("light", VariableValue::Color(hex("#333333"))),
                    ("dark", VariableValue::Color(hex("#444444"))),
                ],
                None,
            ),
        ],
    );

    let semantic = make_collection(
        "Semantic",
        "light",
        vec![("light", "Light"), ("dark", "Dark")],
        vec![make_var(
            "bg",
            VariableType::Color,
            vec![
                (
                    "light",
                    VariableValue::Alias {
                        collection: "Palette".to_owned(),
                        name: "a".to_owned(),
                    },
                ),
                (
                    "dark",
                    VariableValue::Alias {
                        collection: "Palette".to_owned(),
                        name: "b".to_owned(),
                    },
                ),
            ],
            None,
        )],
    );

    AkDesignDocument {
        name: "MultiAxisAliases".to_owned(),
        collections: BTreeMap::from([palette, semantic]),
        ..Default::default()
    }
}

#[test]
fn css_export_preserves_multi_axis_alias_dependencies() {
    let doc = multi_axis_alias_doc();
    let resolved = resolve_tokens(&doc, None).expect("resolve multi-axis doc");
    let css = export_tokens(&doc, &resolved, TokenExportFormat::Css).expect("export css");

    assert_eq!(
        css,
        concat!(
            ":root {\n",
            "  --palette-a: #111111;\n",
            "  --palette-b: #333333;\n",
            "  --semantic-bg: var(--palette-a);\n",
            "}\n",
            "\n",
            "[data-mode-palette=\"dark\"] {\n",
            "  --palette-a: #222222;\n",
            "  --palette-b: #444444;\n",
            "}\n",
            "\n",
            "[data-mode-semantic=\"dark\"] {\n",
            "  --semantic-bg: var(--palette-b);\n",
            "}\n"
        )
    );

    let alias_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "Semantic.bg".to_owned(),
            parse_token_override_value("$Palette/b", None).expect("parse alias override"),
        )]),
        ..Default::default()
    };
    let alias_resolved =
        resolve_tokens(&doc, Some(&alias_overlay)).expect("resolve with alias override");
    let alias_css = export_tokens_with_overlay(
        &doc,
        &alias_resolved,
        Some(&alias_overlay),
        TokenExportFormat::Css,
    )
    .expect("export css with alias override");
    assert_eq!(
        alias_css,
        concat!(
            ":root {\n",
            "  --palette-a: #111111;\n",
            "  --palette-b: #333333;\n",
            "  --semantic-bg: var(--palette-b);\n",
            "}\n",
            "\n",
            "[data-mode-palette=\"dark\"] {\n",
            "  --palette-a: #222222;\n",
            "  --palette-b: #444444;\n",
            "}\n"
        )
    );
}

#[test]
fn css_export_implicit_overlay_does_not_freeze_dependent_aliases() {
    let doc = multi_axis_alias_doc();
    let overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "Palette.a".to_owned(),
            VariableValue::Color(hex("#ff00aa")),
        )]),
        ..Default::default()
    };
    let resolved = resolve_tokens(&doc, Some(&overlay)).expect("resolve with palette override");
    let css = export_tokens(&doc, &resolved, TokenExportFormat::Css)
        .expect("export css with implicit overlay");

    assert_eq!(
        css,
        concat!(
            ":root {\n",
            "  --palette-a: #ff00aa;\n",
            "  --palette-b: #333333;\n",
            "  --semantic-bg: var(--palette-a);\n",
            "}\n",
            "\n",
            "[data-mode-palette=\"dark\"] {\n",
            "  --palette-b: #444444;\n",
            "}\n",
            "\n",
            "[data-mode-semantic=\"dark\"] {\n",
            "  --semantic-bg: var(--palette-b);\n",
            "}\n"
        )
    );
}

#[test]
fn parse_and_resolve_slash_and_dotted_alias_overrides() {
    let palette_col = VariableCollection {
        name: "Color Palette".to_owned(),
        default_mode: "light".to_owned(),
        modes: vec![
            VariableMode {
                id: "light".to_owned(),
                name: "Light".to_owned(),
            },
            VariableMode {
                id: "dark".to_owned(),
                name: "Dark".to_owned(),
            },
        ],
        variables: BTreeMap::from([make_var(
            "blue.500",
            VariableType::Color,
            vec![
                ("light", VariableValue::Color(hex("#3b82f6"))),
                ("dark", VariableValue::Color(hex("#60a5fa"))),
            ],
            None,
        )]),
    };
    let dotted_col = make_collection(
        "Design.Colors",
        "base",
        vec![("base", "Base")],
        vec![make_var(
            "primary",
            VariableType::Color,
            vec![("base", VariableValue::Color(hex("#10b981")))],
            None,
        )],
    );
    let semantic_col = make_collection(
        "Semantic",
        "light",
        vec![("light", "Light")],
        vec![
            make_var(
                "accent",
                VariableType::Color,
                vec![("light", VariableValue::Color(hex("#000000")))],
                None,
            ),
            make_var(
                "brand",
                VariableType::Color,
                vec![("light", VariableValue::Color(hex("#000000")))],
                None,
            ),
            make_var(
                "display_ref",
                VariableType::Color,
                vec![("light", VariableValue::Color(hex("#000000")))],
                None,
            ),
        ],
    );

    let doc = AkDesignDocument {
        name: "SlashAndDottedAliases".to_owned(),
        collections: BTreeMap::from([
            ("Palette".to_owned(), palette_col),
            dotted_col,
            semantic_col,
        ]),
        ..Default::default()
    };

    let overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([
            (
                "Semantic.accent".to_owned(),
                parse_token_override_value("$Palette/blue.500", None)
                    .expect("parse slash + dotted var alias"),
            ),
            (
                "Semantic.brand".to_owned(),
                parse_token_override_value("$Design.Colors/primary", None)
                    .expect("parse dotted collection + slash alias"),
            ),
            (
                "Semantic.display_ref".to_owned(),
                parse_token_override_value("$Color Palette/blue.500", None)
                    .expect("parse display-name + slash + dotted var alias"),
            ),
        ]),
        ..Default::default()
    };

    let resolved = resolve_tokens(&doc, Some(&overlay)).expect("resolve dotted/slash aliases");
    assert_eq!(
        resolved.values.get("Semantic.accent"),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );
    assert_eq!(
        resolved.values.get("Semantic.brand"),
        Some(&VariableValue::Color(hex("#10b981")))
    );
    assert_eq!(
        resolved.values.get("Semantic.display_ref"),
        Some(&VariableValue::Color(hex("#3b82f6")))
    );

    for bad in [
        "$",
        "$   ",
        "$.blue",
        "$/blue",
        "$Palette.",
        "$Palette/",
        "$Palette..blue",
        "$Palette/.blue",
    ] {
        let err = parse_token_override_value(bad, None).expect_err("malformed alias must fail");
        assert_eq!(
            err.code(),
            ErrorCode::ValidationError,
            "malformed alias `{bad}` must fail with validation error"
        );
    }
}

#[test]
fn merge_theme_overlays_for_doc_canonicalizes_precedence() {
    let palette_col = VariableCollection {
        name: "Color Palette".to_owned(),
        default_mode: "light".to_owned(),
        modes: vec![
            VariableMode {
                id: "light".to_owned(),
                name: "Light".to_owned(),
            },
            VariableMode {
                id: "dark".to_owned(),
                name: "Dark".to_owned(),
            },
        ],
        variables: BTreeMap::from([make_var(
            "blue.500",
            VariableType::Color,
            vec![
                ("light", VariableValue::Color(hex("#3b82f6"))),
                ("dark", VariableValue::Color(hex("#60a5fa"))),
            ],
            None,
        )]),
    };
    let doc = AkDesignDocument {
        name: "OverlayPrecedence".to_owned(),
        collections: BTreeMap::from([("Palette".to_owned(), palette_col)]),
        ..Default::default()
    };

    let qualified_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Palette".to_owned(), "light".to_owned())]),
        token_overrides: BTreeMap::from([(
            "Palette.blue.500".to_owned(),
            VariableValue::Color(hex("#111111")),
        )]),
        ..Default::default()
    };
    let bare_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Color Palette".to_owned(), "Dark".to_owned())]),
        token_overrides: BTreeMap::from([(
            "blue.500".to_owned(),
            VariableValue::Color(hex("#222222")),
        )]),
        ..Default::default()
    };

    let merged_bare =
        merge_theme_overlays_for_doc(&doc, &[qualified_overlay.clone(), bare_overlay])
            .expect("later unique bare override wins");
    assert_eq!(merged_bare.token_overrides.len(), 1);
    assert_eq!(
        merged_bare.token_overrides.get("Palette.blue.500"),
        Some(&VariableValue::Color(hex("#222222")))
    );
    assert_eq!(
        merged_bare.active_modes.get("Palette").map(String::as_str),
        Some("dark")
    );
    let resolved_bare =
        resolve_tokens(&doc, Some(&merged_bare)).expect("merged bare overlay resolves");
    assert_eq!(
        resolved_bare.values.get("Palette.blue.500"),
        Some(&VariableValue::Color(hex("#222222")))
    );

    let display_name_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "Color Palette/blue.500".to_owned(),
            VariableValue::Color(hex("#333333")),
        )]),
        ..Default::default()
    };
    let merged_display =
        merge_theme_overlays_for_doc(&doc, &[qualified_overlay, display_name_overlay])
            .expect("later display-name override wins without conflict");
    assert_eq!(merged_display.token_overrides.len(), 1);
    assert_eq!(
        merged_display.token_overrides.get("Palette.blue.500"),
        Some(&VariableValue::Color(hex("#333333")))
    );
    let resolved_display =
        resolve_tokens(&doc, Some(&merged_display)).expect("merged display overlay resolves");
    assert_eq!(
        resolved_display.values.get("Palette.blue.500"),
        Some(&VariableValue::Color(hex("#333333")))
    );
}
