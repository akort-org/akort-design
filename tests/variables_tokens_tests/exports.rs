use std::collections::BTreeMap;

use akort_design::ir::{
    Effect, EffectKind, FontSpec, GradientStop, McpStructuredContent, NodeId, NodeKind, NodeRecord,
    Paint, PaintKind, SharedStyle, SharedStyleKind, Stroke, TextData, TextStyle, ThemeOverlay,
    Transform2D, VariableType, VariableValue,
};
use akort_design::variables::{
    TokenExportFormat, export_tokens, export_tokens_with_overlay, get_variable_defs,
    get_variable_defs_mcp, parse_token_override_value, resolve_shared_style, resolve_tokens,
    tailwind_css_var_name,
};

use crate::common::{golden_doc, hex, layered_theme_doc, make_var, multi_axis_alias_doc};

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
                    interpolation: Default::default(),
                },
                ..Default::default()
            }],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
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
            documentation: None,
            guides: Vec::new(),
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
                color_token: None,
            }],
            documentation: None,
            guides: Vec::new(),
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
    match mcp.structured_content() {
        McpStructuredContent::VariableDefs(defs) => {
            assert_eq!(defs.node_id.as_deref(), Some("card.root"));
        }
        other => panic!("expected McpStructuredContent::VariableDefs, got {other:?}"),
    }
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
fn f138_scoped_variable_defs_honors_max_expanded_instances_without_silent_drop() {
    use crate::common::make_collection;
    use akort_design::error::DesignError;
    use akort_design::ir::{AkDesignDocument, PageMeta};
    use akort_design::limits::DesignLimits;
    use akort_design::variables::resolve::get_variable_defs_with_limits;

    let mut doc = AkDesignDocument {
        name: "F138 Scoped Expansion".to_owned(),
        ..AkDesignDocument::default()
    };
    let (col_k, col_v) = make_collection(
        "Color",
        "light",
        vec![("light", "Light")],
        vec![make_var(
            "accent",
            VariableType::Color,
            vec![("light", VariableValue::Color(hex("#2563eb")))],
            None,
        )],
    );
    doc.collections.insert(col_k, col_v);

    let comp_id = NodeId::new("comp.chip");
    let comp_child_id = NodeId::new("comp.chip.dot");
    let mut comp_child = NodeRecord {
        kind: NodeKind::Rectangle,
        name: "Dot".to_owned(),
        ..NodeRecord::default()
    };
    comp_child
        .variable_bindings
        .fields
        .insert("fill".to_owned(), "Color.accent".to_owned());
    let mut comp = NodeRecord {
        kind: NodeKind::Component,
        name: "Chip".to_owned(),
        children: vec![comp_child_id.clone()],
        ..NodeRecord::default()
    };
    comp.variable_bindings
        .fields
        .insert("stroke".to_owned(), "Color.accent".to_owned());

    let board_id = NodeId::new("screen.board");
    let mut board = NodeRecord {
        kind: NodeKind::Frame,
        name: "Board".to_owned(),
        ..NodeRecord::default()
    };
    doc.nodes.insert(comp_child_id, comp_child);
    doc.nodes.insert(comp_id.clone(), comp);

    for i in 0..12 {
        let inst_id = NodeId::new(format!("inst.chip.{i}"));
        let inst = NodeRecord {
            kind: NodeKind::Instance,
            name: format!("Chip{i}"),
            component_id: Some(comp_id.clone()),
            ..NodeRecord::default()
        };
        board.children.push(inst_id.clone());
        doc.nodes.insert(inst_id, inst);
    }
    doc.nodes.insert(board_id.clone(), board);
    doc.pages.push(PageMeta {
        id: NodeId::new("page.1"),
        name: "Page 1".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![comp_id, board_id.clone()],
    });
    // 15 authored nodes total (1 artboard + 2 component nodes + 12 instances),
    // expanding to 24 bound occurrences (12 component roots + 12 component children).
    assert_eq!(doc.nodes.len(), 15);

    let low_authored = DesignLimits {
        max_nodes: 15,
        ..DesignLimits::default()
    };
    let ok_report = get_variable_defs_with_limits(
        &doc,
        Some(board_id.as_str()),
        None,
        Some("json"),
        &low_authored,
    )
    .expect("max_nodes=15 must not truncate 24 valid expanded component bindings");
    assert_eq!(
        ok_report.bindings.len(),
        24,
        "all 24 expanded component bindings must be reported"
    );

    let low_expanded = DesignLimits {
        max_expanded_instances: 15,
        ..DesignLimits::default()
    };
    let err = get_variable_defs_with_limits(
        &doc,
        Some(board_id.as_str()),
        None,
        Some("json"),
        &low_expanded,
    )
    .expect_err("max_expanded_instances=15 must return LimitExceeded instead of silently stopping");
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_EXPANDED_INSTANCES",
                actual: 16,
                max: 15,
            }
        ),
        "expected MAX_EXPANDED_INSTANCES LimitExceeded(actual=16, max=15), got {err:?}"
    );
}
