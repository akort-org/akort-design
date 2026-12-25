use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, ColorRgba, NodeId, NodeKind, NodeRecord, Paint, PaintKind, TextData,
    TextStyle, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};

pub(crate) fn hex(s: &str) -> ColorRgba {
    ColorRgba::from_hex(s).expect("valid hex color")
}

pub(crate) fn make_var(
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
            semantic: None,
            usage: None,
        },
    )
}

pub(crate) fn make_collection(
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

pub(crate) fn layered_theme_doc() -> AkDesignDocument {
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

pub(crate) fn golden_doc() -> AkDesignDocument {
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

pub(crate) fn multi_axis_alias_doc() -> AkDesignDocument {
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

pub(crate) fn nested_instance_limits_doc() -> AkDesignDocument {
    let mut doc = layered_theme_doc();
    let comp_outer_id = NodeId::new("comp.outer");
    let nested_inst_id = NodeId::new("comp.outer.nested");
    let comp_inner_id = NodeId::new("comp.inner");
    let inner_label_id = NodeId::new("comp.inner.label");
    let inst_outer_id = NodeId::new("inst.outer");

    doc.nodes.insert(
        comp_outer_id.clone(),
        NodeRecord {
            id: comp_outer_id.clone(),
            children: vec![nested_inst_id.clone()],
            kind: NodeKind::Component,
            name: "Outer".to_owned(),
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
        nested_inst_id.clone(),
        NodeRecord {
            id: nested_inst_id.clone(),
            parent: Some(comp_outer_id.clone()),
            kind: NodeKind::Instance,
            name: "Nested".to_owned(),
            component_id: Some(comp_inner_id.clone()),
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
    doc.nodes.insert(
        comp_inner_id.clone(),
        NodeRecord {
            id: comp_inner_id.clone(),
            children: vec![inner_label_id.clone()],
            kind: NodeKind::Component,
            name: "Inner".to_owned(),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        inner_label_id.clone(),
        NodeRecord {
            id: inner_label_id.clone(),
            parent: Some(comp_inner_id.clone()),
            kind: NodeKind::Text,
            name: "InnerLabel".to_owned(),
            text: Some(TextData {
                content: "Deep".to_owned(),
                default_style: TextStyle {
                    color_token: Some("$Semantic.fg".to_owned()),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        inst_outer_id.clone(),
        NodeRecord {
            id: inst_outer_id.clone(),
            kind: NodeKind::Instance,
            name: "OuterInstance".to_owned(),
            component_id: Some(comp_outer_id),
            ..Default::default()
        },
    );
    doc
}
