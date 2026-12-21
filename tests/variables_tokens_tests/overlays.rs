use std::collections::BTreeMap;

use akort_design::error::ErrorCode;
use akort_design::ir::{
    AkDesignDocument, ExpandedInstance, FontSpec, NodeId, NodeKind, NodeRecord, OccurrenceId,
    PageMeta, Paint, PaintKind, SharedStyle, SharedStyleKind, TextData, TextStyle, ThemeOverlay,
    VariableCollection, VariableMode, VariableType, VariableValue,
};
use akort_design::scene::expand_scene;
use akort_design::variables::{
    merge_theme_overlays, merge_theme_overlays_for_doc, parse_token_override_value,
    resolve_document_bindings, resolve_tokens, resolve_view_bindings,
};

use crate::common::{hex, layered_theme_doc, make_collection, make_var};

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
