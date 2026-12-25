use std::collections::BTreeMap;

use akort_design::codegen::get_design_context;
use akort_design::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, CornerRadii, ExpandedInstance, LayoutBox, LayoutMode,
    NodeId, NodeKind, NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedStyleSnapshot,
    ResolvedTokenValue, ResolvedView, SharedStyle, SharedStyleKind, Stroke, TextData, TextStyle,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};

use crate::common::build_card_fixture;

#[test]
fn f19_occurrence_node_values_and_resolved_styles_override_global_tokens() {
    let mut doc = AkDesignDocument::default();
    let light_bg = ColorRgba::from_hex("#ffffff").unwrap();
    let dark_bg = ColorRgba::from_hex("#111827").unwrap();
    let light_fg = ColorRgba::from_hex("#0f172a").unwrap();
    let dark_fg = ColorRgba::from_hex("#f8fafc").unwrap();
    let light_border = ColorRgba::from_hex("#cbd5e1").unwrap();
    let dark_border = ColorRgba::from_hex("#334155").unwrap();

    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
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
            variables: BTreeMap::from([
                (
                    "bg.card".to_owned(),
                    VariableDef {
                        name: "bg.card".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            ("light".to_owned(), VariableValue::Color(light_bg)),
                            ("dark".to_owned(), VariableValue::Color(dark_bg)),
                        ]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
                (
                    "fg.primary".to_owned(),
                    VariableDef {
                        name: "fg.primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            ("light".to_owned(), VariableValue::Color(light_fg)),
                            ("dark".to_owned(), VariableValue::Color(dark_fg)),
                        ]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
                (
                    "border".to_owned(),
                    VariableDef {
                        name: "border".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            ("light".to_owned(), VariableValue::Color(light_border)),
                            ("dark".to_owned(), VariableValue::Color(dark_border)),
                        ]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
            ]),
        },
    );
    doc.collections.insert(
        "Metrics".to_owned(),
        VariableCollection {
            name: "Metrics".to_owned(),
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
            variables: BTreeMap::from([(
                "space.md".to_owned(),
                VariableDef {
                    name: "space.md".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([
                        ("light".to_owned(), VariableValue::Float(8.0)),
                        ("dark".to_owned(), VariableValue::Float(16.0)),
                    ]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );

    let paint_style = SharedStyle {
        name: "Surface.Card".to_owned(),
        kind: SharedStyleKind::Paint,
        paints: vec![Paint {
            visible: true,
            kind: PaintKind::Solid {
                color: dark_bg,
                token_ref: Some("Theme.bg.card".to_owned()),
            },
            ..Paint::default()
        }],
        ..SharedStyle::default()
    };
    let text_style = SharedStyle {
        name: "Text.Title".to_owned(),
        kind: SharedStyleKind::Text,
        text_style: Some(TextStyle {
            font_size: 16.0,
            color: Some(dark_fg),
            color_token: Some("Theme.fg.primary".to_owned()),
            ..TextStyle::default()
        }),
        ..SharedStyle::default()
    };
    doc.styles
        .insert("Surface.Card".to_owned(), paint_style.clone());
    doc.styles
        .insert("Text.Title".to_owned(), text_style.clone());

    let title = NodeRecord {
        id: NodeId::new("card.title"),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Text,
        name: "Title".to_owned(),
        width: 180.0,
        height: 24.0,
        style_refs: BTreeMap::from([("text".to_owned(), "Text.Title".to_owned())]),
        text: Some(TextData {
            content: "Dark Card".to_owned(),
            default_style: TextStyle {
                font_size: 16.0,
                color: None,
                color_token: None,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let card = NodeRecord {
        id: NodeId::new("card"),
        children: vec![NodeId::new("card.title")],
        kind: NodeKind::Frame,
        name: "Card".to_owned(),
        width: 240.0,
        height: 100.0,
        fills: Vec::new(),
        strokes: vec![Stroke {
            paint: Paint {
                visible: true,
                kind: PaintKind::Solid {
                    color: light_border,
                    token_ref: Some("Theme.border".to_owned()),
                },
                ..Paint::default()
            },
            weight: 1.0,
            ..Stroke::default()
        }],
        style_refs: BTreeMap::from([("fill".to_owned(), "Surface.Card".to_owned())]),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 8.0,
            ..AutoLayout::default()
        }),
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([("gap".to_owned(), "Metrics.space.md".to_owned())]),
        },
        ..NodeRecord::default()
    };
    doc.nodes.insert(NodeId::new("card"), card.clone());
    doc.nodes.insert(NodeId::new("card.title"), title.clone());

    let card_occ = OccurrenceId::new("card_dark");
    let title_occ = OccurrenceId::new("card_dark/title");
    let mut resolved = ResolvedView::default();
    resolved
        .active_modes
        .insert("Theme".to_owned(), "light".to_owned());
    resolved
        .tokens
        .active_modes
        .insert("Theme".to_owned(), "light".to_owned());
    resolved
        .tokens
        .values
        .insert("Theme.bg.card".to_owned(), VariableValue::Color(light_bg));
    resolved.tokens.values.insert(
        "Theme.fg.primary".to_owned(),
        VariableValue::Color(light_fg),
    );
    resolved.tokens.values.insert(
        "Theme.border".to_owned(),
        VariableValue::Color(light_border),
    );
    resolved
        .tokens
        .values
        .insert("Metrics.space.md".to_owned(), VariableValue::Float(8.0));

    resolved.instances.insert(
        card_occ.clone(),
        ExpandedInstance {
            occurrence_id: card_occ.clone(),
            source_node_id: NodeId::new("card"),
            component_id: None,
            parent: None,
            children: vec![title_occ.clone()],
            effective_node: card,
        },
    );
    resolved.instances.insert(
        title_occ.clone(),
        ExpandedInstance {
            occurrence_id: title_occ.clone(),
            source_node_id: NodeId::new("card.title"),
            component_id: None,
            parent: Some(card_occ.clone()),
            children: Vec::new(),
            effective_node: title,
        },
    );
    resolved.bindings.node_values.insert(
        card_occ.clone(),
        BTreeMap::from([
            (
                "strokes[0].color".to_owned(),
                VariableValue::Color(dark_border),
            ),
            ("gap".to_owned(), VariableValue::Float(16.0)),
        ]),
    );
    resolved.bindings.resolved_styles.insert(
        card_occ.clone(),
        BTreeMap::from([(
            "fill".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "Surface.Card".to_owned(),
                style_kind: "paint".to_owned(),
                paints: paint_style.paints,
                resolved_tokens: BTreeMap::from([(
                    "Theme.bg.card".to_owned(),
                    VariableValue::Color(dark_bg),
                )]),
                ..ResolvedStyleSnapshot::default()
            },
        )]),
    );
    resolved.bindings.resolved_styles.insert(
        title_occ.clone(),
        BTreeMap::from([(
            "text".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "Text.Title".to_owned(),
                style_kind: "text".to_owned(),
                text_style: text_style.text_style,
                resolved_tokens: BTreeMap::from([(
                    "Theme.fg.primary".to_owned(),
                    VariableValue::Color(dark_fg),
                )]),
                ..ResolvedStyleSnapshot::default()
            },
        )]),
    );

    let gpui = get_design_context(&doc, &resolved, "card_dark", Some("gpui"), None).unwrap();
    assert!(gpui.code.contains(".bg(gpui::rgb(theme::THEME_BG_CARD))"));
    assert!(
        gpui.code
            .contains(".text_color(gpui::rgb(theme::THEME_FG_PRIMARY))")
    );
    assert!(
        gpui.code
            .contains(".border_color(gpui::rgb(theme::THEME_BORDER))")
    );
    assert!(
        gpui.code
            .contains(".gap(gpui::px(theme::METRICS_SPACE_MD))")
    );
    assert_eq!(
        gpui.resolved_tokens.get("Theme.bg.card"),
        Some(&ResolvedTokenValue::String("#111827".into()))
    );
    assert_eq!(
        gpui.resolved_tokens.get("Theme.fg.primary"),
        Some(&ResolvedTokenValue::String("#f8fafc".into()))
    );
    assert_eq!(
        gpui.resolved_tokens.get("Theme.border"),
        Some(&ResolvedTokenValue::String("#334155".into()))
    );
    assert_eq!(
        gpui.resolved_tokens.get("Metrics.space.md"),
        Some(&ResolvedTokenValue::Number(16.0))
    );
    assert!(
        gpui.diagnostics.is_empty(),
        "diagnostics: {:?}",
        gpui.diagnostics
    );

    let react =
        get_design_context(&doc, &resolved, "card_dark", Some("react-tailwind"), None).unwrap();
    assert!(react.code.contains("bg-[var(--color-theme-bg-card)]"));
    assert!(react.code.contains("text-[var(--color-theme-fg-primary)]"));
    assert!(react.code.contains("border-[var(--color-theme-border)]"));
    assert!(react.code.contains("gap-[var(--spacing-metrics-space-md)]"));
    assert_eq!(
        react.resolved_tokens.get("Theme.bg.card"),
        Some(&ResolvedTokenValue::String("#111827".into()))
    );
    assert_eq!(
        react.resolved_tokens.get("Theme.fg.primary"),
        Some(&ResolvedTokenValue::String("#f8fafc".into()))
    );
    assert_eq!(
        react.resolved_tokens.get("Theme.border"),
        Some(&ResolvedTokenValue::String("#334155".into()))
    );
    assert!(
        react.diagnostics.is_empty(),
        "diagnostics: {:?}",
        react.diagnostics
    );
}

#[test]
fn f28_absolute_and_non_auto_layout_children_emit_computed_offsets() {
    let mut doc = AkDesignDocument::default();
    let badge = NodeRecord {
        id: NodeId::new("canvas.badge"),
        parent: Some(NodeId::new("canvas")),
        kind: NodeKind::Frame,
        name: "Badge".to_owned(),
        width: 40.0,
        height: 20.0,
        corner_radii: CornerRadii::uniform(4.0),
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#22c55e").unwrap(),
                token_ref: None,
            },
            ..Paint::default()
        }],
        ..NodeRecord::default()
    };
    let label = NodeRecord {
        id: NodeId::new("canvas.label"),
        parent: Some(NodeId::new("canvas")),
        kind: NodeKind::Text,
        name: "Label".to_owned(),
        width: 60.0,
        height: 18.0,
        text: Some(TextData {
            content: "Hi".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let canvas = NodeRecord {
        id: NodeId::new("canvas"),
        children: vec![NodeId::new("canvas.badge"), NodeId::new("canvas.label")],
        kind: NodeKind::Frame,
        name: "Canvas".to_owned(),
        width: 200.0,
        height: 120.0,
        auto_layout: None,
        ..NodeRecord::default()
    };
    doc.nodes.insert(NodeId::new("canvas"), canvas.clone());
    doc.nodes.insert(NodeId::new("canvas.badge"), badge.clone());
    doc.nodes.insert(NodeId::new("canvas.label"), label.clone());

    let mut resolved = ResolvedView::default();
    let canvas_occ = OccurrenceId::new("canvas");
    let badge_occ = OccurrenceId::new("canvas/badge");
    let label_occ = OccurrenceId::new("canvas/label");
    resolved.instances.insert(
        canvas_occ.clone(),
        ExpandedInstance {
            occurrence_id: canvas_occ.clone(),
            source_node_id: NodeId::new("canvas"),
            component_id: None,
            parent: None,
            children: vec![badge_occ.clone(), label_occ.clone()],
            effective_node: canvas,
        },
    );
    resolved.instances.insert(
        badge_occ.clone(),
        ExpandedInstance {
            occurrence_id: badge_occ.clone(),
            source_node_id: NodeId::new("canvas.badge"),
            component_id: None,
            parent: Some(canvas_occ.clone()),
            children: Vec::new(),
            effective_node: badge,
        },
    );
    resolved.instances.insert(
        label_occ.clone(),
        ExpandedInstance {
            occurrence_id: label_occ.clone(),
            source_node_id: NodeId::new("canvas.label"),
            component_id: None,
            parent: Some(canvas_occ.clone()),
            children: Vec::new(),
            effective_node: label,
        },
    );
    resolved.layout.insert(
        canvas_occ.clone(),
        LayoutBox {
            x: 100.0,
            y: 200.0,
            width: 200.0,
            height: 120.0,
            render_x: 100.0,
            render_y: 200.0,
            render_width: 200.0,
            render_height: 120.0,
        },
    );
    resolved.layout.insert(
        badge_occ,
        LayoutBox {
            x: 112.0,
            y: 224.0,
            width: 40.0,
            height: 20.0,
            render_x: 112.0,
            render_y: 224.0,
            render_width: 40.0,
            render_height: 20.0,
        },
    );
    resolved.layout.insert(
        label_occ,
        LayoutBox {
            x: 140.0,
            y: 208.0,
            width: 60.0,
            height: 18.0,
            render_x: 140.0,
            render_y: 208.0,
            render_width: 60.0,
            render_height: 18.0,
        },
    );

    let gpui = get_design_context(&doc, &resolved, "canvas", Some("gpui"), None).unwrap();
    assert!(gpui.code.contains(".relative()"), "{}", gpui.code);
    assert_eq!(gpui.code.matches(".absolute()").count(), 2, "{}", gpui.code);
    assert!(gpui.code.contains(".left(px(12))"), "{}", gpui.code);
    assert!(gpui.code.contains(".top(px(24))"), "{}", gpui.code);
    assert!(gpui.code.contains(".left(px(40))"), "{}", gpui.code);
    assert!(gpui.code.contains(".top(px(8))"), "{}", gpui.code);

    let react =
        get_design_context(&doc, &resolved, "canvas", Some("react-tailwind"), None).unwrap();
    assert!(
        react
            .code
            .contains("className=\"relative w-[200px] h-[120px]\""),
        "{}",
        react.code
    );
    assert!(
        react.code.contains("absolute left-[12px] top-[24px]"),
        "{}",
        react.code
    );
    assert!(
        react.code.contains("absolute left-[40px] top-[8px]"),
        "{}",
        react.code
    );

    let swift = get_design_context(&doc, &resolved, "canvas", Some("swiftui"), None).unwrap();
    assert!(
        swift.code.contains("ZStack(alignment: .topLeading) {"),
        "{}",
        swift.code
    );
    assert!(
        swift.code.contains(".offset(x: 12, y: 24)"),
        "{}",
        swift.code
    );
    assert!(
        swift.code.contains(".offset(x: 40, y: 8)"),
        "{}",
        swift.code
    );

    let compose =
        get_design_context(&doc, &resolved, "canvas", Some("kotlin-compose"), None).unwrap();
    assert!(
        compose.code.contains(".offset(x = 12.dp, y = 24.dp)"),
        "{}",
        compose.code
    );
    assert!(
        compose
            .code
            .contains("modifier = Modifier.offset(x = 40.dp, y = 8.dp)"),
        "{}",
        compose.code
    );

    if let Some(inst) = resolved.instances.get_mut(&canvas_occ) {
        inst.effective_node.auto_layout = Some(AutoLayout {
            mode: LayoutMode::None,
            ..AutoLayout::default()
        });
    }
    let gpui_none = get_design_context(&doc, &resolved, "canvas", Some("gpui"), None).unwrap();
    assert!(gpui_none.code.contains(".relative()"), "{}", gpui_none.code);
    assert_eq!(
        gpui_none.code.matches(".absolute()").count(),
        2,
        "{}",
        gpui_none.code
    );

    let (mut card_doc, mut card_resolved) = build_card_fixture();
    let pin = NodeRecord {
        id: NodeId::new("card.pin"),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Frame,
        name: "Pin".to_owned(),
        width: 16.0,
        height: 16.0,
        layout_positioning_absolute: true,
        ..NodeRecord::default()
    };
    card_doc.nodes.insert(NodeId::new("card.pin"), pin.clone());
    let pin_occ = OccurrenceId::new("card/pin");
    card_resolved.instances.insert(
        pin_occ.clone(),
        ExpandedInstance {
            occurrence_id: pin_occ.clone(),
            source_node_id: NodeId::new("card.pin"),
            component_id: None,
            parent: Some(OccurrenceId::new("card")),
            children: Vec::new(),
            effective_node: pin,
        },
    );
    if let Some(card_inst) = card_resolved.instances.get_mut(&OccurrenceId::new("card")) {
        card_inst.children.push(pin_occ.clone());
    }
    card_resolved.layout.insert(
        pin_occ,
        LayoutBox {
            x: 25.0,
            y: 35.0,
            width: 16.0,
            height: 16.0,
            render_x: 25.0,
            render_y: 35.0,
            render_width: 16.0,
            render_height: 16.0,
        },
    );

    let auto_gpui =
        get_design_context(&card_doc, &card_resolved, "card", Some("gpui"), None).unwrap();
    assert!(auto_gpui.code.contains(".relative()"), "{}", auto_gpui.code);
    assert_eq!(
        auto_gpui.code.matches(".absolute()").count(),
        1,
        "{}",
        auto_gpui.code
    );
    assert!(
        auto_gpui.code.contains(".left(px(15))"),
        "{}",
        auto_gpui.code
    );
    assert!(
        auto_gpui.code.contains(".top(px(15))"),
        "{}",
        auto_gpui.code
    );

    let auto_react = get_design_context(
        &card_doc,
        &card_resolved,
        "card",
        Some("react-tailwind"),
        None,
    )
    .unwrap();
    assert!(auto_react.code.contains("relative"), "{}", auto_react.code);
    assert_eq!(
        auto_react.code.matches("absolute left-[").count(),
        1,
        "{}",
        auto_react.code
    );
    assert!(
        auto_react.code.contains("absolute left-[15px] top-[15px]"),
        "{}",
        auto_react.code
    );

    let auto_swift =
        get_design_context(&card_doc, &card_resolved, "card", Some("swiftui"), None).unwrap();
    assert_eq!(
        auto_swift.code.matches(".offset(x:").count(),
        1,
        "{}",
        auto_swift.code
    );
    assert!(
        auto_swift.code.contains(".offset(x: 15, y: 15)"),
        "{}",
        auto_swift.code
    );

    let auto_compose = get_design_context(
        &card_doc,
        &card_resolved,
        "card",
        Some("kotlin-compose"),
        None,
    )
    .unwrap();
    assert_eq!(
        auto_compose.code.matches(".offset(x =").count(),
        1,
        "{}",
        auto_compose.code
    );
    assert!(
        auto_compose.code.contains(".offset(x = 15.dp, y = 15.dp)"),
        "{}",
        auto_compose.code
    );
}
