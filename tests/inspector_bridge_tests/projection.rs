use std::collections::BTreeMap;

use akort_design::inspector_bridge::{
    InspectorFigRef, ProjectionOptions, project_resolved_to_inspector_v1, project_to_inspector_v1,
    validate_inspector_v1_json,
};
use akort_design::ir::{
    AutoLayout, ColorRgba, CornerRadii, ExpandedInstance, InstanceOverride, LayoutMode, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding, Paint, PaintKind, ResolvedView,
    SourceId, TextData, TextStyle, Transform2D, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue,
};
use akort_design::scene::expand_scene;
use serde_json::Value;

use crate::common::{layout_box, make_artboard, make_doc_with_page, solid_paint};

#[test]
fn projects_full_document_with_tokens_fig_and_validates() {
    let mut board = make_artboard("screen.home", "Home Screen", 390.0, 844.0);
    board.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        gap: 12.0,
        padding: Padding::uniform(16.0),
        ..AutoLayout::default()
    });
    board.fills = vec![solid_paint(1.0, 1.0, 1.0, 1.0, 1.0, Some("surface"))];
    board.children = vec![
        NodeId::new("row-card"),
        NodeId::new("abs-holder"),
        NodeId::new("hero-img"),
    ];

    let mut row_card = NodeRecord {
        id: NodeId::new("row-card"),
        source_id: Some(SourceId::new_unchecked("card.header")),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 358.0,
        height: 64.0,
        corner_radii: CornerRadii::uniform(12.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            padding: Padding::uniform(10.0),
            ..AutoLayout::default()
        }),
        fills: vec![solid_paint(0.0, 0.0, 0.0, 1.0, 1.0, Some("brand/primary"))],
        children: vec![NodeId::new("badge"), NodeId::new("title")],
        ..NodeRecord::default()
    };
    let badge = NodeRecord {
        id: NodeId::new("badge"),
        parent: Some(row_card.id.clone()),
        kind: NodeKind::Rectangle,
        width: 24.0,
        height: 24.0,
        corner_radii: CornerRadii::uniform(6.0),
        fills: vec![solid_paint(1.0, 0.0, 0.0, 1.0, 0.5, None)],
        ..NodeRecord::default()
    };
    let title = NodeRecord {
        id: NodeId::new("title"),
        parent: Some(row_card.id.clone()),
        kind: NodeKind::Text,
        width: 120.0,
        height: 20.0,
        text: Some(TextData {
            content: "Hello Akort".to_owned(),
            default_style: TextStyle {
                font_size: 18.0,
                color: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
                color_token: Some("surface".to_owned()),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    row_card.order_key = "0".to_owned();

    let abs_holder = NodeRecord {
        id: NodeId::new("abs-holder"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 300.0,
        height: 120.0,
        children: vec![NodeId::new("free-rect")],
        ..NodeRecord::default()
    };
    let free_rect = NodeRecord {
        id: NodeId::new("free-rect"),
        parent: Some(abs_holder.id.clone()),
        kind: NodeKind::RoundedRectangle,
        width: 80.0,
        height: 40.0,
        corner_radii: CornerRadii::uniform(4.0),
        fills: vec![solid_paint(0.0, 0.5, 1.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };
    let hero_img = NodeRecord {
        id: NodeId::new("hero-img"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Image,
        width: 200.0,
        height: 100.0,
        image_asset: Some("assets/hero.png".to_owned()),
        ..NodeRecord::default()
    };

    let mut doc = make_doc_with_page(
        "Demo App",
        vec![board.id.clone()],
        vec![
            board, row_card, badge, title, abs_holder, free_rect, hero_img,
        ],
    );

    let mut variables = BTreeMap::new();
    let mut surface_modes = BTreeMap::new();
    surface_modes.insert(
        "light".to_owned(),
        VariableValue::Color(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
    );
    surface_modes.insert(
        "dark".to_owned(),
        VariableValue::Color(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
    );
    variables.insert(
        "surface".to_owned(),
        VariableDef {
            name: "surface".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: surface_modes,
            description: None,
            semantic: None,
            usage: None,
        },
    );
    let mut primary_modes = BTreeMap::new();
    primary_modes.insert(
        "light".to_owned(),
        VariableValue::Alias {
            collection: "theme".to_owned(),
            name: "accent".to_owned(),
        },
    );
    variables.insert(
        "brand/primary".to_owned(),
        VariableDef {
            name: "brand/primary".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: primary_modes,
            description: None,
            semantic: None,
            usage: None,
        },
    );
    let mut accent_modes = BTreeMap::new();
    accent_modes.insert(
        "light".to_owned(),
        VariableValue::Color(ColorRgba::new(0.2, 0.4, 0.8, 1.0)),
    );
    variables.insert(
        "accent".to_owned(),
        VariableDef {
            name: "accent".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: accent_modes,
            description: None,
            semantic: None,
            usage: None,
        },
    );
    let mut gap_modes = BTreeMap::new();
    gap_modes.insert("light".to_owned(), VariableValue::Float(12.0));
    variables.insert(
        "space-md".to_owned(),
        VariableDef {
            name: "space-md".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: gap_modes,
            description: None,
            semantic: None,
            usage: None,
        },
    );
    let mut fs_modes = BTreeMap::new();
    fs_modes.insert("light".to_owned(), VariableValue::Float(16.0));
    variables.insert(
        "font-size-body".to_owned(),
        VariableDef {
            name: "font-size-body".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: fs_modes,
            description: None,
            semantic: None,
            usage: None,
        },
    );
    doc.collections.insert(
        "theme".to_owned(),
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
            variables,
        },
    );

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("screen.home"),
        layout_box(0.0, 0.0, 390.0, 844.0),
    );
    layout.insert(
        OccurrenceId::new("screen.home/abs-holder"),
        layout_box(20.0, 100.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen.home/abs-holder/free-rect"),
        layout_box(55.0, 140.0, 80.0, 40.0),
    );

    let opts = ProjectionOptions {
        fig: Some(InspectorFigRef {
            file_key: "abc_123-XYZ".to_owned(),
            node_id: Some("1:42".to_owned()),
            url: Some("https://www.figma.com/design/abc_123-XYZ/Demo?node-id=1-42".to_owned()),
        }),
        pretty: true,
        ..ProjectionOptions::default()
    };

    let result = project_to_inspector_v1(&doc, &layout, &opts).expect("projection succeeds");
    assert_eq!(result.artboard_count, 1);
    assert_eq!(result.layer_count, 6);
    assert_eq!(result.truncated_layers, 0);
    validate_inspector_v1_json(result.json.as_bytes()).expect("validates cleanly");

    let parsed: Value = serde_json::from_str(&result.json).expect("valid json");
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["artboards"][0]["fill"], "$surface");
    assert_eq!(parsed["tokens"]["spacing"]["space-md"], 12.0);
    assert_eq!(parsed["tokens"]["font_sizes"]["font-size-body"], 16.0);

    let board_children = parsed["artboards"][0]["children"]
        .as_array()
        .expect("board children");
    for child in board_children {
        assert!(child.get("x").is_none());
        assert!(child.get("y").is_none());
    }

    let header = &board_children[0];
    assert_eq!(header["layout"], "row");
    assert_eq!(header["fill"], "$brand-primary");
    assert_eq!(header["children"][0]["fill"], "#ff000080");
    assert!(header["children"][0].get("x").is_none());
    assert!(header["children"][1].get("y").is_none());
    assert_eq!(header["children"][1]["fill"], "$surface");

    let free_rect_json = &board_children[1]["children"][0];
    assert_eq!(free_rect_json["x"], 35.0);
    assert_eq!(free_rect_json["y"], 40.0);
}
#[test]
fn unsupported_kinds_fallback_to_rect_or_supplied_png_asset() {
    let mut board = make_artboard("board", "Fallbacks", 300.0, 300.0);
    let kinds = [
        ("n-ellipse", NodeKind::Ellipse),
        ("n-vector", NodeKind::Vector),
        ("n-star", NodeKind::Star),
        ("n-polygon", NodeKind::Polygon),
        ("n-line", NodeKind::Line),
        ("n-bool", NodeKind::BooleanOperation),
        ("n-icon", NodeKind::Icon),
    ];
    board.children = kinds.iter().map(|(id, _)| NodeId::new(*id)).collect();
    let mut nodes = vec![board];
    for (id, kind) in kinds {
        nodes.push(NodeRecord {
            id: NodeId::new(id),
            parent: Some(NodeId::new("board")),
            kind,
            width: 40.0,
            height: 20.0,
            fills: vec![solid_paint(0.1, 0.2, 0.3, 1.0, 1.0, None)],
            ..NodeRecord::default()
        });
    }
    let doc = make_doc_with_page("Fallback Doc", vec![NodeId::new("board")], nodes);

    let mut fallback_png_assets = BTreeMap::new();
    fallback_png_assets.insert(NodeId::new("n-vector"), "renders/vec.png".to_owned());
    let opts = ProjectionOptions {
        fallback_png_assets,
        ..ProjectionOptions::default()
    };
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &opts).expect("ok");
    assert_eq!(result.layer_count, 7);
    assert!(result.warnings.len() >= 6);

    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let children = parsed["artboards"][0]["children"].as_array().expect("arr");
    assert_eq!(children[0]["type"], "rect");
    assert_eq!(children[0]["radius"], 10.0);
    assert_eq!(children[1]["type"], "image");
    assert_eq!(children[1]["asset"], "renders/vec.png");
    for child in &children[2..7] {
        assert_eq!(child["type"], "rect");
    }
}
#[test]
fn multi_fill_stack_picks_topmost_visible_solid_fill() {
    let mut board = make_artboard("fills", "Fills", 200.0, 200.0);
    board.children = vec![NodeId::new("target")];
    let target = NodeRecord {
        id: NodeId::new("target"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Rectangle,
        width: 50.0,
        height: 50.0,
        fills: vec![
            solid_paint(0.0, 1.0, 0.0, 1.0, 1.0, None),
            Paint {
                visible: true,
                opacity: 1.0,
                kind: PaintKind::GradientLinear {
                    stops: Vec::new(),
                    transform: Transform2D::identity(),
                    interpolation: Default::default(),
                },
                ..Paint::default()
            },
            Paint {
                visible: false,
                opacity: 1.0,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
                ..Paint::default()
            },
            solid_paint(0.0, 0.0, 1.0, 1.0, 0.0, None),
        ],
        ..NodeRecord::default()
    };
    let doc = make_doc_with_page("Fills", vec![board.id.clone()], vec![board, target]);
    let result =
        project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default()).expect("ok");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    assert_eq!(parsed["artboards"][0]["children"][0]["fill"], "#00ff00");
}
#[test]
fn projects_expanded_instances_via_resolved_view_with_unique_ids_and_layout() {
    let comp_btn = NodeRecord {
        id: NodeId::new("comp-btn"),
        kind: NodeKind::Component,
        name: "Button".to_owned(),
        width: 160.0,
        height: 44.0,
        children: vec![NodeId::new("comp-label"), NodeId::new("comp-dot")],
        ..NodeRecord::default()
    };
    let comp_label = NodeRecord {
        id: NodeId::new("comp-label"),
        source_id: Some(SourceId::new_unchecked("label")),
        parent: Some(comp_btn.id.clone()),
        kind: NodeKind::Text,
        name: "Label".to_owned(),
        width: 90.0,
        height: 20.0,
        text: Some(TextData {
            content: "Default".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let comp_dot = NodeRecord {
        id: NodeId::new("comp-dot"),
        source_id: Some(SourceId::new_unchecked("dot")),
        parent: Some(comp_btn.id.clone()),
        kind: NodeKind::Rectangle,
        name: "Dot".to_owned(),
        width: 12.0,
        height: 12.0,
        fills: vec![solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };

    let mut board = make_artboard("screen", "Instances", 400.0, 300.0);
    board.children = vec![NodeId::new("btn-primary"), NodeId::new("btn-secondary")];

    let btn_primary = NodeRecord {
        id: NodeId::new("btn-primary"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        width: 160.0,
        height: 44.0,
        component_id: Some(comp_btn.id.clone()),
        instance_overrides: vec![
            InstanceOverride {
                target_path: "label".to_owned(),
                value: OverrideValue::Text("Continue".to_owned()),
            },
            InstanceOverride {
                target_path: "dot".to_owned(),
                value: OverrideValue::Visible(false),
            },
        ],
        ..NodeRecord::default()
    };
    let btn_secondary = NodeRecord {
        id: NodeId::new("btn-secondary"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        width: 160.0,
        height: 44.0,
        component_id: Some(comp_btn.id.clone()),
        instance_overrides: vec![
            InstanceOverride {
                target_path: "label".to_owned(),
                value: OverrideValue::Text("Cancel".to_owned()),
            },
            InstanceOverride {
                target_path: "dot".to_owned(),
                value: OverrideValue::Fills(vec![solid_paint(0.0, 0.0, 1.0, 1.0, 1.0, None)]),
            },
        ],
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Resolved Instances",
        vec![board.id.clone()],
        vec![
            board,
            comp_btn,
            comp_label,
            comp_dot,
            btn_primary,
            btn_secondary,
        ],
    );

    let instances = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("screen"),
        layout_box(0.0, 0.0, 400.0, 300.0),
    );
    layout.insert(
        OccurrenceId::new("screen/btn-primary"),
        layout_box(20.0, 30.0, 160.0, 44.0),
    );
    layout.insert(
        OccurrenceId::new("screen/btn-primary/comp-label"),
        layout_box(44.0, 42.0, 90.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/btn-secondary"),
        layout_box(20.0, 90.0, 160.0, 44.0),
    );
    layout.insert(
        OccurrenceId::new("screen/btn-secondary/comp-label"),
        layout_box(44.0, 102.0, 80.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/btn-secondary/comp-dot"),
        layout_box(148.0, 106.0, 12.0, 12.0),
    );

    let resolved = ResolvedView {
        instances,
        layout,
        ..ResolvedView::default()
    };

    let result = project_resolved_to_inspector_v1(&doc, &resolved, &ProjectionOptions::default())
        .expect("resolved projection succeeds");
    assert_eq!(result.artboard_count, 1);
    assert_eq!(result.layer_count, 5);
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");

    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let boards_children = parsed["artboards"][0]["children"].as_array().expect("arr");
    assert_eq!(boards_children.len(), 2);

    let primary_children = boards_children[0]["children"].as_array().expect("p");
    assert_eq!(primary_children.len(), 1);
    assert_eq!(primary_children[0]["text"], "Continue");
    assert_eq!(primary_children[0]["x"], 24.0);
    assert_eq!(primary_children[0]["y"], 12.0);

    let secondary_children = boards_children[1]["children"].as_array().expect("s");
    assert_eq!(secondary_children.len(), 2);
    assert_eq!(secondary_children[0]["text"], "Cancel");
    assert_eq!(secondary_children[0]["x"], 24.0);
    assert_eq!(secondary_children[0]["y"], 12.0);
    assert_eq!(secondary_children[1]["fill"], "#0000ff");
    assert_eq!(secondary_children[1]["x"], 128.0);
    assert_eq!(secondary_children[1]["y"], 16.0);
    assert_ne!(primary_children[0]["id"], secondary_children[0]["id"]);

    let mut fallback_board = make_artboard("flat-board", "Flat", 200.0, 100.0);
    fallback_board.children = vec![NodeId::new("btn-flat")];
    let btn_flat = NodeRecord {
        id: NodeId::new("btn-flat"),
        parent: Some(fallback_board.id.clone()),
        kind: NodeKind::Instance,
        width: 100.0,
        height: 40.0,
        ..NodeRecord::default()
    };
    let caption_node = NodeRecord {
        id: NodeId::new("caption"),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Resolved via fallback".to_owned(),
            default_style: TextStyle {
                font_size: 13.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let flat_doc = make_doc_with_page(
        "Flat Fallback",
        vec![fallback_board.id.clone()],
        vec![fallback_board, btn_flat.clone()],
    );
    let mut flat_instances = BTreeMap::new();
    flat_instances.insert(
        OccurrenceId::new("btn-flat"),
        ExpandedInstance {
            occurrence_id: OccurrenceId::new("btn-flat"),
            source_node_id: NodeId::new("btn-flat"),
            component_id: Some(NodeId::new("missing-comp")),
            parent: Some(OccurrenceId::new("flat-board")),
            children: vec![OccurrenceId::new("btn-flat/caption")],
            effective_node: btn_flat,
        },
    );
    flat_instances.insert(
        OccurrenceId::new("btn-flat/caption"),
        ExpandedInstance {
            occurrence_id: OccurrenceId::new("btn-flat/caption"),
            source_node_id: NodeId::new("caption"),
            component_id: Some(NodeId::new("missing-comp")),
            parent: Some(OccurrenceId::new("btn-flat")),
            children: Vec::new(),
            effective_node: caption_node,
        },
    );
    let flat_resolved = ResolvedView {
        instances: flat_instances,
        ..ResolvedView::default()
    };
    let flat_res =
        project_resolved_to_inspector_v1(&flat_doc, &flat_resolved, &ProjectionOptions::default())
            .expect("flat fallback succeeds");
    validate_inspector_v1_json(flat_res.json.as_bytes()).expect("valid");
    let flat_parsed: Value = serde_json::from_str(&flat_res.json).expect("json");
    assert_eq!(
        flat_parsed["artboards"][0]["children"][0]["children"][0]["text"],
        "Resolved via fallback"
    );
}
#[test]
fn zero_alpha_literal_and_token_fills_do_not_mask_lower_fills() {
    let mut board = make_artboard("board-main", "Alpha Fills", 300.0, 300.0);
    board.children = vec![
        NodeId::new("literal-alpha-rect"),
        NodeId::new("literal-alpha-frame"),
        NodeId::new("literal-alpha-fallback"),
        NodeId::new("token-alpha-rect"),
        NodeId::new("token-alpha-fallback"),
        NodeId::new("text-zero-token"),
        NodeId::new("text-zero-literal"),
        NodeId::new("opaque-token-rect"),
    ];

    let lower_green = solid_paint(0.0, 1.0, 0.0, 1.0, 1.0, None);
    let upper_zero_literal = solid_paint(1.0, 0.0, 0.0, 0.0, 1.0, None);
    let upper_zero_token = solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, Some("clear"));
    let upper_opaque_token = solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, Some("opaque"));

    let mut board_alpha = make_artboard("board-alpha", "Alpha Board", 100.0, 100.0);
    board_alpha.fills = vec![lower_green.clone(), upper_zero_token.clone()];

    let nodes = vec![
        board,
        NodeRecord {
            id: NodeId::new("literal-alpha-rect"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Rectangle,
            width: 40.0,
            height: 40.0,
            fills: vec![lower_green.clone(), upper_zero_literal.clone()],
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("literal-alpha-frame"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Frame,
            width: 40.0,
            height: 40.0,
            fills: vec![lower_green.clone(), upper_zero_literal.clone()],
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("literal-alpha-fallback"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Vector,
            width: 40.0,
            height: 40.0,
            fills: vec![lower_green.clone(), upper_zero_literal],
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("token-alpha-rect"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Rectangle,
            width: 40.0,
            height: 40.0,
            fills: vec![lower_green.clone(), upper_zero_token.clone()],
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("token-alpha-fallback"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Vector,
            width: 40.0,
            height: 40.0,
            fills: vec![lower_green.clone(), upper_zero_token],
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("text-zero-token"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Text,
            text: Some(TextData {
                content: "Token".to_owned(),
                default_style: TextStyle {
                    font_size: 14.0,
                    color_token: Some("clear".to_owned()),
                    color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
                    ..TextStyle::default()
                },
                ..TextData::default()
            }),
            fills: vec![lower_green.clone()],
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("text-zero-literal"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Text,
            text: Some(TextData {
                content: "Literal".to_owned(),
                default_style: TextStyle {
                    font_size: 14.0,
                    color_token: None,
                    color: Some(ColorRgba::new(1.0, 0.0, 0.0, 0.0)),
                    ..TextStyle::default()
                },
                ..TextData::default()
            }),
            fills: vec![lower_green.clone()],
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("opaque-token-rect"),
            parent: Some(NodeId::new("board-main")),
            kind: NodeKind::Rectangle,
            width: 40.0,
            height: 40.0,
            fills: vec![lower_green, upper_opaque_token],
            ..NodeRecord::default()
        },
        board_alpha,
    ];

    let mut doc = make_doc_with_page(
        "Alpha Fills",
        vec![NodeId::new("board-main"), NodeId::new("board-alpha")],
        nodes,
    );
    let mut variables = BTreeMap::new();
    variables.insert(
        "clear".to_owned(),
        VariableDef {
            name: "clear".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "default".to_owned(),
                VariableValue::Color(ColorRgba::new(1.0, 0.0, 0.0, 0.0)),
            )]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    variables.insert(
        "opaque".to_owned(),
        VariableDef {
            name: "opaque".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "default".to_owned(),
                VariableValue::Color(ColorRgba::new(0.0, 0.0, 1.0, 1.0)),
            )]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    doc.collections.insert(
        "theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables,
        },
    );

    let result =
        project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default()).expect("ok");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let children = parsed["artboards"][0]["children"].as_array().expect("arr");
    assert_eq!(children[0]["fill"], "#00ff00");
    assert_eq!(children[1]["fill"], "#00ff00");
    assert_eq!(children[2]["type"], "rect");
    assert_eq!(children[2]["fill"], "#00ff00");
    assert_eq!(children[3]["fill"], "#00ff00");
    assert_eq!(children[4]["type"], "rect");
    assert_eq!(children[4]["fill"], "#00ff00");
    assert_eq!(children[5]["fill"], "#00ff00");
    assert_eq!(children[6]["fill"], "#00ff00");
    assert_eq!(children[7]["fill"], "$opaque");
    assert_eq!(parsed["artboards"][1]["fill"], "#00ff00");
}
#[test]
fn image_bare_hash_uses_valid_fallback_png_and_validates_per_candidate() {
    let mut board = make_artboard("board-img", "Image Fallbacks", 300.0, 300.0);
    board.children = vec![
        NodeId::new("img-by-node"),
        NodeId::new("img-by-source"),
        NodeId::new("img-no-fallback"),
        NodeId::new("vec-by-source"),
    ];

    let nodes = vec![
        board,
        NodeRecord {
            id: NodeId::new("img-by-node"),
            parent: Some(NodeId::new("board-img")),
            kind: NodeKind::Image,
            width: 80.0,
            height: 60.0,
            image_asset: Some("deadbeef0123456789abcdef01234567".to_owned()),
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("img-by-source"),
            source_id: Some(SourceId::new_unchecked("src-img")),
            parent: Some(NodeId::new("board-img")),
            kind: NodeKind::Image,
            width: 80.0,
            height: 60.0,
            image_asset: Some("deadbeef0123456789abcdef01234567".to_owned()),
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("img-no-fallback"),
            parent: Some(NodeId::new("board-img")),
            kind: NodeKind::Image,
            width: 80.0,
            height: 60.0,
            image_asset: Some("deadbeef0123456789abcdef01234567".to_owned()),
            ..NodeRecord::default()
        },
        NodeRecord {
            id: NodeId::new("vec-by-source"),
            source_id: Some(SourceId::new_unchecked("src-vec")),
            parent: Some(NodeId::new("board-img")),
            kind: NodeKind::Vector,
            width: 40.0,
            height: 40.0,
            ..NodeRecord::default()
        },
    ];
    let doc = make_doc_with_page("Image Fallbacks", vec![NodeId::new("board-img")], nodes);

    let mut fallback_png_assets = BTreeMap::new();
    fallback_png_assets.insert(NodeId::new("img-by-node"), "renders/node.png".to_owned());
    fallback_png_assets.insert(NodeId::new("img-by-source"), "../invalid.png".to_owned());
    fallback_png_assets.insert(NodeId::new("src-img"), "renders/source.png".to_owned());
    fallback_png_assets.insert(NodeId::new("vec-by-source"), "not-a-png.jpg".to_owned());
    fallback_png_assets.insert(NodeId::new("src-vec"), "renders/vec-source.png".to_owned());
    let opts = ProjectionOptions {
        fallback_png_assets,
        ..ProjectionOptions::default()
    };

    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &opts).expect("ok");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let children = parsed["artboards"][0]["children"].as_array().expect("arr");
    assert_eq!(children[0]["type"], "image");
    assert_eq!(children[0]["asset"], "renders/node.png");
    assert_eq!(children[1]["type"], "image");
    assert_eq!(children[1]["asset"], "renders/source.png");
    assert_eq!(children[2]["type"], "rect");
    assert_eq!(children[3]["type"], "image");
    assert_eq!(children[3]["asset"], "renders/vec-source.png");
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("img-no-fallback"))
    );
}
