use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::inspector_bridge::{
    InspectorFigRef, ProjectionOptions, project_resolved_to_inspector_v1, project_to_inspector_v1,
    validate_inspector_v1_json,
};
use akort_design::ir::{
    AkDesignDocument, Align, AutoLayout, ColorRgba, CornerRadii, ExpandedInstance,
    InstanceOverride, Justify, LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId,
    OverrideValue, Padding, PageMeta, Paint, PaintKind, ResolvedView, SourceId, TextData,
    TextStyle, Transform2D, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue,
};
use akort_design::limits::{
    MAX_ARTBOARDS, MAX_INSPECTOR_DEPTH, MAX_INSPECTOR_JSON_BYTES, MAX_NODES,
};
use akort_design::scene::expand_scene;
use serde_json::{Value, json};

fn solid_paint(r: f32, g: f32, b: f32, a: f32, opacity: f32, token_ref: Option<&str>) -> Paint {
    Paint {
        visible: true,
        opacity,
        kind: PaintKind::Solid {
            color: ColorRgba::new(r, g, b, a),
            token_ref: token_ref.map(str::to_owned),
        },
        ..Paint::default()
    }
}

fn layout_box(x: f32, y: f32, width: f32, height: f32) -> LayoutBox {
    LayoutBox {
        x,
        y,
        width,
        height,
        render_x: x,
        render_y: y,
        render_width: width,
        render_height: height,
    }
}

fn make_artboard(id: &str, name: &str, width: f32, height: f32) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: Some(SourceId::new_unchecked(id)),
        kind: NodeKind::Frame,
        is_artboard: true,
        name: name.to_owned(),
        width,
        height,
        ..NodeRecord::default()
    }
}

fn make_doc_with_page(name: &str, roots: Vec<NodeId>, nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let mut map = BTreeMap::new();
    for node in nodes {
        map.insert(node.id.clone(), node);
    }
    AkDesignDocument {
        name: name.to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: roots,
        }],
        nodes: map,
        ..AkDesignDocument::default()
    }
}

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
fn absolute_child_grid_and_wrap_disable_stack_and_emit_relative_coords() {
    let mut board = make_artboard("root", "Root", 400.0, 400.0);
    board.children = vec![
        NodeId::new("with-abs"),
        NodeId::new("grid-box"),
        NodeId::new("wrap-box"),
    ];

    let with_abs = NodeRecord {
        id: NodeId::new("with-abs"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 100.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("abs-child")],
        ..NodeRecord::default()
    };
    let abs_child = NodeRecord {
        id: NodeId::new("abs-child"),
        parent: Some(with_abs.id.clone()),
        kind: NodeKind::Rectangle,
        width: 20.0,
        height: 20.0,
        layout_positioning_absolute: true,
        ..NodeRecord::default()
    };
    let grid_box = NodeRecord {
        id: NodeId::new("grid-box"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 100.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Grid,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("grid-child")],
        ..NodeRecord::default()
    };
    let grid_child = NodeRecord {
        id: NodeId::new("grid-child"),
        parent: Some(grid_box.id.clone()),
        kind: NodeKind::Rectangle,
        width: 40.0,
        height: 40.0,
        ..NodeRecord::default()
    };
    let wrap_box = NodeRecord {
        id: NodeId::new("wrap-box"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 100.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            wrap: true,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("wrap-child")],
        ..NodeRecord::default()
    };
    let wrap_child = NodeRecord {
        id: NodeId::new("wrap-child"),
        parent: Some(wrap_box.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Unstacked",
        vec![board.id.clone()],
        vec![
            board, with_abs, abs_child, grid_box, grid_child, wrap_box, wrap_child,
        ],
    );
    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("root"),
        layout_box(0.0, 0.0, 400.0, 400.0),
    );
    layout.insert(
        OccurrenceId::new("root/with-abs"),
        layout_box(10.0, 20.0, 200.0, 100.0),
    );
    layout.insert(
        OccurrenceId::new("root/with-abs/abs-child"),
        layout_box(25.0, 35.0, 20.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("root/grid-box"),
        layout_box(10.0, 130.0, 200.0, 100.0),
    );
    layout.insert(
        OccurrenceId::new("root/grid-box/grid-child"),
        layout_box(14.0, 150.0, 40.0, 40.0),
    );
    layout.insert(
        OccurrenceId::new("root/wrap-box"),
        layout_box(10.0, 240.0, 200.0, 100.0),
    );
    layout.insert(
        OccurrenceId::new("root/wrap-box/wrap-child"),
        layout_box(18.0, 248.0, 30.0, 30.0),
    );

    let result = project_to_inspector_v1(&doc, &layout, &ProjectionOptions::default()).expect("ok");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let children = parsed["artboards"][0]["children"].as_array().expect("arr");
    for (idx, (expected_x, expected_y)) in [(15.0, 15.0), (4.0, 20.0), (8.0, 8.0)]
        .into_iter()
        .enumerate()
    {
        assert!(children[idx].get("layout").is_none());
        assert_eq!(children[idx]["children"][0]["x"], expected_x);
        assert_eq!(children[idx]["children"][0]["y"], expected_y);
    }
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
fn truncates_depth_beyond_16_with_warning() {
    let mut nodes = Vec::new();
    let total_children = MAX_INSPECTOR_DEPTH + 3;
    let mut root = make_artboard("root", "Deep", 200.0, 200.0);
    root.children = vec![NodeId::new("d1")];
    nodes.push(root);
    for d in 1..=total_children {
        let mut n = NodeRecord {
            id: NodeId::new(format!("d{d}")),
            parent: Some(NodeId::new(if d == 1 {
                "root".to_owned()
            } else {
                format!("d{}", d - 1)
            })),
            kind: NodeKind::Frame,
            width: 100.0,
            height: 100.0,
            ..NodeRecord::default()
        };
        if d < total_children {
            n.children = vec![NodeId::new(format!("d{}", d + 1))];
        }
        nodes.push(n);
    }
    let doc = make_doc_with_page("Deep", vec![NodeId::new("root")], nodes);
    let result =
        project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default()).expect("ok");
    assert_eq!(result.layer_count, MAX_INSPECTOR_DEPTH);
    assert_eq!(result.truncated_layers, 3);
    assert!(result.warnings.iter().any(|w| w.contains("depth")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}

#[test]
fn truncates_layers_beyond_5000_with_warning() {
    let extra = 25usize;
    let mut root = make_artboard("root", "Many Layers", 500.0, 500.0);
    let mut nodes = Vec::with_capacity(MAX_NODES + extra + 1);
    for i in 0..(MAX_NODES + extra) {
        let id = NodeId::new(format!("r{i}"));
        root.children.push(id.clone());
        nodes.push(NodeRecord {
            id,
            parent: Some(NodeId::new("root")),
            kind: NodeKind::Rectangle,
            width: 4.0,
            height: 4.0,
            ..NodeRecord::default()
        });
    }
    nodes.push(root);
    let doc = make_doc_with_page("Many", vec![NodeId::new("root")], nodes);
    let result =
        project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default()).expect("ok");
    assert_eq!(result.layer_count, MAX_NODES);
    assert_eq!(result.truncated_layers, extra);
    assert!(result.warnings.iter().any(|w| w.contains("5000")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}

#[test]
fn caps_artboards_at_64_with_warning() {
    let total = MAX_ARTBOARDS + 4;
    let mut roots = Vec::with_capacity(total);
    let mut nodes = Vec::with_capacity(total);
    for i in 0..total {
        let id = format!("board-{i}");
        roots.push(NodeId::new(&id));
        nodes.push(make_artboard(&id, &format!("Board {i}"), 100.0, 100.0));
    }
    let doc = make_doc_with_page("Many Boards", roots, nodes);
    let result =
        project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default()).expect("ok");
    assert_eq!(result.artboard_count, MAX_ARTBOARDS);
    assert!(result.warnings.iter().any(|w| w.contains("artboard count")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}

#[test]
fn sanitizes_and_disambiguates_ids_and_control_chars() {
    let long_prefix = "a".repeat(70);
    let mut board = make_artboard("board/main", "Line1\nLine2", 100.0, 100.0);
    board.children = vec![
        NodeId::new(format!("{long_prefix}-1")),
        NodeId::new(format!("{long_prefix}-2")),
        NodeId::new("msg"),
    ];
    let c1 = NodeRecord {
        id: NodeId::new(format!("{long_prefix}-1")),
        source_id: None,
        parent: Some(board.id.clone()),
        kind: NodeKind::Rectangle,
        width: 10.0,
        height: 10.0,
        ..NodeRecord::default()
    };
    let c2 = NodeRecord {
        id: NodeId::new(format!("{long_prefix}-2")),
        source_id: None,
        parent: Some(board.id.clone()),
        kind: NodeKind::Rectangle,
        width: 10.0,
        height: 10.0,
        ..NodeRecord::default()
    };
    let msg = NodeRecord {
        id: NodeId::new("msg"),
        source_id: None,
        parent: Some(board.id.clone()),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Hello\r\nWorld\t\u{0007}!".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let doc = make_doc_with_page(
        "Doc\tName",
        vec![board.id.clone()],
        vec![board, c1, c2, msg],
    );
    let result =
        project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default()).expect("ok");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let id1 = parsed["artboards"][0]["children"][0]["id"]
        .as_str()
        .expect("id1");
    let id2 = parsed["artboards"][0]["children"][1]["id"]
        .as_str()
        .expect("id2");
    assert_ne!(id1, id2);
    assert!(id1.len() <= 64);
    assert!(id2.len() <= 64);
    assert_eq!(parsed["name"], "Doc Name");
    assert_eq!(parsed["artboards"][0]["name"], "Line1 Line2");
    assert_eq!(
        parsed["artboards"][0]["children"][2]["text"],
        "Hello World !"
    );
}

fn assert_invalid(value: Value) {
    let bytes = serde_json::to_vec(&value).expect("serialize");
    assert!(
        validate_inspector_v1_json(&bytes).is_err(),
        "expected validation failure for: {value}"
    );
}

#[test]
fn validator_rejects_every_schema_violation() {
    assert_invalid(json!({
        "schema_version": 1,
        "extra": true,
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "tokens": { "colors": { "bg": "#fff" }, "bogus": {} },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "fig": { "file_key": "abc", "extra": 1 },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{ "id": "a", "width": 10, "height": 10, "bogus": 1 }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "frame", "id": "f", "width": 10, "height": 10, "extra": 1 }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "rect", "id": "r", "width": 10, "height": 10, "text": "no" }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "text", "id": "t", "text": "hi", "font_size": 12, "width": 10 }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "image", "id": "i", "width": 10, "height": 10, "asset": "a.png", "fill": "#fff" }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "layout": "column",
            "children": [{ "type": "rect", "id": "r", "x": 0, "width": 10, "height": 10 }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{ "id": "a", "width": 10, "height": 10, "fill": "#1234" }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{ "id": "a", "width": 10, "height": 10, "fill": "$missing" }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{ "id": "bad id!", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [
            { "id": "dup", "width": 10, "height": 10 },
            { "id": "dup", "width": 10, "height": 10 }
        ]
    }));
    assert_invalid(json!({ "schema_version": 1, "artboards": [] }));
    let too_many: Vec<Value> = (0..65)
        .map(|i| json!({ "id": format!("a{i}"), "width": 10, "height": 10 }))
        .collect();
    assert_invalid(json!({ "schema_version": 1, "artboards": too_many }));

    let mut deep = json!({ "type": "rect", "id": "d17", "width": 1, "height": 1 });
    for d in (1..=16).rev() {
        deep = json!({
            "type": "frame",
            "id": format!("d{d}"),
            "width": 10,
            "height": 10,
            "children": [deep]
        });
    }
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{ "id": "a", "width": 10, "height": 10, "children": [deep] }]
    }));

    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "image", "id": "i", "width": 10, "height": 10, "asset": "../escape.png" }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "image", "id": "i", "width": 10, "height": 10, "asset": "foo.jpg" }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "fig": { "file_key": "abc", "url": "http://www.figma.com/file/abc" },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "fig": { "file_key": "abc", "url": "https://evil.example.com/file/abc" },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "text", "id": "t", "text": "ok", "font_size": 0 }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "width": 10,
            "height": 10,
            "children": [{ "type": "text", "id": "t", "text": "bad\ntext", "font_size": 12 }]
        }]
    }));
    assert_invalid(json!({
        "schema_version": 1,
        "name": "bad\u{0000}name",
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));

    let too_many_layers: Vec<Value> = (0..=MAX_NODES)
        .map(|i| json!({ "type": "rect", "id": format!("l{i}"), "width": 1, "height": 1 }))
        .collect();
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{ "id": "a", "width": 10, "height": 10, "children": too_many_layers }]
    }));

    let oversized = vec![b' '; MAX_INSPECTOR_JSON_BYTES + 1];
    assert!(matches!(
        validate_inspector_v1_json(&oversized),
        Err(DesignError::LimitExceeded { .. })
    ));

    // Invalid schema_version: wrong, non-integer, and missing.
    assert_invalid(json!({
        "schema_version": 2,
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 0,
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": "1",
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "schema_version": 1.5,
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    assert_invalid(json!({
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));

    // Token-group count, type, range, and key boundaries.
    let mut colors_max = serde_json::Map::new();
    let mut spacing_max = serde_json::Map::new();
    let mut font_sizes_max = serde_json::Map::new();
    for i in 0..256 {
        colors_max.insert(format!("c{i}"), json!("#112233"));
        spacing_max.insert(format!("s{i}"), json!(i as f64));
        font_sizes_max.insert(format!("f{i}"), json!((i + 1) as f64));
    }
    let at_token_max = serde_json::to_vec(&json!({
        "schema_version": 1,
        "tokens": {
            "colors": colors_max.clone(),
            "spacing": spacing_max.clone(),
            "font_sizes": font_sizes_max.clone()
        },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }))
    .expect("serialize");
    validate_inspector_v1_json(&at_token_max).expect("exact token-group max is valid");

    colors_max.insert("c256".to_owned(), json!("#112233"));
    assert_invalid(json!({
        "schema_version": 1,
        "tokens": { "colors": colors_max },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    spacing_max.insert("s256".to_owned(), json!(1.0));
    assert_invalid(json!({
        "schema_version": 1,
        "tokens": { "spacing": spacing_max },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));
    font_sizes_max.insert("f256".to_owned(), json!(12.0));
    assert_invalid(json!({
        "schema_version": 1,
        "tokens": { "font_sizes": font_sizes_max },
        "artboards": [{ "id": "a", "width": 10, "height": 10 }]
    }));

    for bad_tokens in [
        json!({ "colors": [] }),
        json!({ "spacing": [] }),
        json!({ "font_sizes": [] }),
        json!({ "colors": { "bg": 123 } }),
        json!({ "colors": { "bg": "#12" } }),
        json!({ "colors": { "bg": "blue" } }),
        json!({ "colors": { "bg": "#12345" } }),
        json!({ "colors": { "bad key!": "#fff" } }),
        json!({ "spacing": { "sm": "8" } }),
        json!({ "spacing": { "neg": -1 } }),
        json!({ "spacing": { "huge": 1_000_001 } }),
        json!({ "spacing": { "bad key!": 8 } }),
        json!({ "font_sizes": { "body": "14" } }),
        json!({ "font_sizes": { "zero": 0 } }),
        json!({ "font_sizes": { "neg": -1 } }),
        json!({ "font_sizes": { "huge": 1_001 } }),
        json!({ "font_sizes": { "bad key!": 14 } }),
    ] {
        assert_invalid(json!({
            "schema_version": 1,
            "tokens": bad_tokens,
            "artboards": [{ "id": "a", "width": 10, "height": 10 }]
        }));
    }

    // Extents, coordinates, spacing, radius, and font_size boundaries.
    for bad_artboard in [
        json!({ "id": "a", "width": 0, "height": 10 }),
        json!({ "id": "a", "width": -5, "height": 10 }),
        json!({ "id": "a", "width": 1_000_001, "height": 10 }),
        json!({ "id": "a", "width": 10, "height": 0 }),
        json!({ "id": "a", "width": 10, "height": -5 }),
        json!({ "id": "a", "width": 10, "height": 1_000_001 }),
        json!({ "id": "a", "x": -1_000_001, "width": 10, "height": 10 }),
        json!({ "id": "a", "x": 1_000_001, "width": 10, "height": 10 }),
        json!({ "id": "a", "y": -1_000_001, "width": 10, "height": 10 }),
        json!({ "id": "a", "y": 1_000_001, "width": 10, "height": 10 }),
        json!({ "id": "a", "gap": -1, "width": 10, "height": 10 }),
        json!({ "id": "a", "gap": 1_000_001, "width": 10, "height": 10 }),
        json!({ "id": "a", "padding": -1, "width": 10, "height": 10 }),
        json!({ "id": "a", "padding": 1_000_001, "width": 10, "height": 10 }),
    ] {
        assert_invalid(json!({ "schema_version": 1, "artboards": [bad_artboard] }));
    }

    for bad_child in [
        json!({ "type": "frame", "id": "f", "width": -1, "height": 10 }),
        json!({ "type": "frame", "id": "f", "width": 1_000_001, "height": 10 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": -1 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": 1_000_001 }),
        json!({ "type": "frame", "id": "f", "x": -1_000_001, "width": 10, "height": 10 }),
        json!({ "type": "frame", "id": "f", "y": 1_000_001, "width": 10, "height": 10 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": 10, "gap": -1 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": 10, "gap": 1_000_001 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": 10, "padding": -1 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": 10, "padding": 1_000_001 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": 10, "radius": -1 }),
        json!({ "type": "frame", "id": "f", "width": 10, "height": 10, "radius": 1_000_001 }),
        json!({ "type": "rect", "id": "r", "width": -1, "height": 10 }),
        json!({ "type": "rect", "id": "r", "width": 10, "height": 1_000_001 }),
        json!({ "type": "rect", "id": "r", "width": 10, "height": 10, "radius": -1 }),
        json!({ "type": "rect", "id": "r", "width": 10, "height": 10, "radius": 1_000_001 }),
        json!({ "type": "text", "id": "t", "text": "ok", "font_size": 1_001 }),
        json!({ "type": "text", "id": "t", "text": "a".repeat(4_097), "font_size": 12 }),
    ] {
        assert_invalid(json!({
            "schema_version": 1,
            "artboards": [{ "id": "a", "width": 10, "height": 10, "children": [bad_child] }]
        }));
    }

    let valid_exact_bounds = serde_json::to_vec(&json!({
        "schema_version": 1,
        "artboards": [{
            "id": "a",
            "x": -1_000_000,
            "y": 1_000_000,
            "width": 1_000_000,
            "height": 1_000_000,
            "gap": 0,
            "padding": 1_000_000,
            "children": [
                {
                    "type": "rect",
                    "id": "r",
                    "x": -1_000_000,
                    "y": 1_000_000,
                    "width": 0,
                    "height": 1_000_000,
                    "radius": 1_000_000
                },
                {
                    "type": "text",
                    "id": "t",
                    "text": "a".repeat(4_096),
                    "font_size": 1_000
                }
            ]
        }]
    }))
    .expect("serialize");
    validate_inspector_v1_json(&valid_exact_bounds).expect("exact numeric/text bounds are valid");
}

#[test]
fn non_uniform_padding_alignment_justify_and_reverse_z_disable_stack() {
    let mut board = make_artboard("board", "Stack Fidelity", 600.0, 600.0);
    board.children = vec![
        NodeId::new("uniform-row"),
        NodeId::new("non-uniform-pad"),
        NodeId::new("justify-between"),
        NodeId::new("align-center"),
        NodeId::new("reverse-z"),
    ];

    let uniform_row = NodeRecord {
        id: NodeId::new("uniform-row"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 60.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            padding: Padding::uniform(12.0),
            justify: Justify::Start,
            align_items: Align::Start,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("u-rect")],
        ..NodeRecord::default()
    };
    let u_rect = NodeRecord {
        id: NodeId::new("u-rect"),
        parent: Some(uniform_row.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        ..NodeRecord::default()
    };

    let non_uniform_pad = NodeRecord {
        id: NodeId::new("non-uniform-pad"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 60.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            padding: Padding {
                top: 8.0,
                right: 16.0,
                bottom: 8.0,
                left: 16.0,
            },
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("np-rect")],
        ..NodeRecord::default()
    };
    let np_rect = NodeRecord {
        id: NodeId::new("np-rect"),
        parent: Some(non_uniform_pad.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        ..NodeRecord::default()
    };

    let justify_between = NodeRecord {
        id: NodeId::new("justify-between"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 60.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            padding: Padding::uniform(10.0),
            justify: Justify::SpaceBetween,
            align_items: Align::Start,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("jb-rect")],
        ..NodeRecord::default()
    };
    let jb_rect = NodeRecord {
        id: NodeId::new("jb-rect"),
        parent: Some(justify_between.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        ..NodeRecord::default()
    };

    let align_center = NodeRecord {
        id: NodeId::new("align-center"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 80.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 6.0,
            padding: Padding::uniform(10.0),
            justify: Justify::Start,
            align_items: Align::Center,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("ac-rect")],
        ..NodeRecord::default()
    };
    let ac_rect = NodeRecord {
        id: NodeId::new("ac-rect"),
        parent: Some(align_center.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        ..NodeRecord::default()
    };

    let reverse_z = NodeRecord {
        id: NodeId::new("reverse-z"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 80.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 6.0,
            padding: Padding::uniform(10.0),
            justify: Justify::Start,
            align_items: Align::Start,
            reverse_z_index: true,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("rz-rect")],
        ..NodeRecord::default()
    };
    let rz_rect = NodeRecord {
        id: NodeId::new("rz-rect"),
        parent: Some(reverse_z.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Stack Fidelity",
        vec![board.id.clone()],
        vec![
            board,
            uniform_row,
            u_rect,
            non_uniform_pad,
            np_rect,
            justify_between,
            jb_rect,
            align_center,
            ac_rect,
            reverse_z,
            rz_rect,
        ],
    );

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("board"),
        layout_box(0.0, 0.0, 600.0, 600.0),
    );
    layout.insert(
        OccurrenceId::new("board/uniform-row"),
        layout_box(10.0, 10.0, 200.0, 60.0),
    );
    layout.insert(
        OccurrenceId::new("board/uniform-row/u-rect"),
        layout_box(22.0, 22.0, 30.0, 30.0),
    );
    layout.insert(
        OccurrenceId::new("board/non-uniform-pad"),
        layout_box(10.0, 80.0, 200.0, 60.0),
    );
    layout.insert(
        OccurrenceId::new("board/non-uniform-pad/np-rect"),
        layout_box(26.0, 88.0, 30.0, 30.0),
    );
    layout.insert(
        OccurrenceId::new("board/justify-between"),
        layout_box(10.0, 150.0, 200.0, 60.0),
    );
    layout.insert(
        OccurrenceId::new("board/justify-between/jb-rect"),
        layout_box(150.0, 160.0, 30.0, 30.0),
    );
    layout.insert(
        OccurrenceId::new("board/align-center"),
        layout_box(10.0, 220.0, 200.0, 80.0),
    );
    layout.insert(
        OccurrenceId::new("board/align-center/ac-rect"),
        layout_box(75.0, 240.0, 30.0, 30.0),
    );
    layout.insert(
        OccurrenceId::new("board/reverse-z"),
        layout_box(10.0, 310.0, 200.0, 80.0),
    );
    layout.insert(
        OccurrenceId::new("board/reverse-z/rz-rect"),
        layout_box(20.0, 335.0, 30.0, 30.0),
    );

    let result = project_to_inspector_v1(&doc, &layout, &ProjectionOptions::default()).expect("ok");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let children = parsed["artboards"][0]["children"].as_array().expect("arr");

    assert_eq!(children[0]["layout"], "row");
    assert_eq!(children[0]["gap"], 8.0);
    assert_eq!(children[0]["padding"], 12.0);
    assert!(children[0]["children"][0].get("x").is_none());
    assert!(children[0]["children"][0].get("y").is_none());

    for (idx, (expected_x, expected_y)) in [(16.0, 8.0), (140.0, 10.0), (65.0, 20.0), (10.0, 25.0)]
        .into_iter()
        .enumerate()
    {
        let frame = &children[idx + 1];
        assert!(frame.get("layout").is_none());
        assert!(frame.get("gap").is_none());
        assert!(frame.get("padding").is_none());
        assert_eq!(frame["children"][0]["x"], expected_x);
        assert_eq!(frame["children"][0]["y"], expected_y);
    }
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
fn projects_direct_component_instances_with_overrides_variants_and_cycle_guard() {
    let btn_set = NodeRecord {
        id: NodeId::new("btn-set"),
        kind: NodeKind::ComponentSet,
        name: "ButtonSet".to_owned(),
        children: vec![NodeId::new("btn-sm"), NodeId::new("btn-lg")],
        ..NodeRecord::default()
    };
    let btn_sm = NodeRecord {
        id: NodeId::new("btn-sm"),
        parent: Some(btn_set.id.clone()),
        kind: NodeKind::Component,
        name: "Size=Small".to_owned(),
        children: vec![NodeId::new("lbl-sm")],
        ..NodeRecord::default()
    };
    let lbl_sm = NodeRecord {
        id: NodeId::new("lbl-sm"),
        source_id: Some(SourceId::new_unchecked("label")),
        parent: Some(btn_sm.id.clone()),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Small".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let btn_lg = NodeRecord {
        id: NodeId::new("btn-lg"),
        parent: Some(btn_set.id.clone()),
        kind: NodeKind::Component,
        name: "Size=Large".to_owned(),
        children: vec![
            NodeId::new("lbl-lg"),
            NodeId::new("img-lg"),
            NodeId::new("ico-lg"),
            NodeId::new("bg-lg"),
        ],
        ..NodeRecord::default()
    };
    let lbl_lg = NodeRecord {
        id: NodeId::new("lbl-lg"),
        source_id: Some(SourceId::new_unchecked("label")),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Text,
        name: "Label".to_owned(),
        text: Some(TextData {
            content: "Large".to_owned(),
            default_style: TextStyle {
                font_size: 16.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let img_lg = NodeRecord {
        id: NodeId::new("img-lg"),
        source_id: Some(SourceId::new_unchecked("photo")),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Image,
        name: "Photo".to_owned(),
        width: 24.0,
        height: 24.0,
        image_asset: Some("assets/default.png".to_owned()),
        ..NodeRecord::default()
    };
    let ico_lg = NodeRecord {
        id: NodeId::new("ico-lg"),
        source_id: Some(SourceId::new_unchecked("icon")),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Icon,
        name: "Glyph".to_owned(),
        width: 16.0,
        height: 16.0,
        icon_name: Some("star".to_owned()),
        ..NodeRecord::default()
    };
    let bg_lg = NodeRecord {
        id: NodeId::new("bg-lg"),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Rectangle,
        name: "Surface".to_owned(),
        width: 120.0,
        height: 40.0,
        fills: vec![solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };

    let card = NodeRecord {
        id: NodeId::new("card"),
        kind: NodeKind::Component,
        name: "Card".to_owned(),
        width: 300.0,
        height: 120.0,
        children: vec![NodeId::new("hdr"), NodeId::new("card-cta")],
        ..NodeRecord::default()
    };
    let hdr = NodeRecord {
        id: NodeId::new("hdr"),
        source_id: Some(SourceId::new_unchecked("header")),
        parent: Some(card.id.clone()),
        kind: NodeKind::Frame,
        name: "Header".to_owned(),
        width: 280.0,
        height: 40.0,
        children: vec![NodeId::new("hdr-title")],
        ..NodeRecord::default()
    };
    let hdr_title = NodeRecord {
        id: NodeId::new("hdr-title"),
        source_id: Some(SourceId::new_unchecked("title")),
        parent: Some(hdr.id.clone()),
        kind: NodeKind::Text,
        name: "Title".to_owned(),
        text: Some(TextData {
            content: "Card".to_owned(),
            default_style: TextStyle {
                font_size: 18.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let card_cta = NodeRecord {
        id: NodeId::new("card-cta"),
        source_id: Some(SourceId::new_unchecked("cta")),
        parent: Some(card.id.clone()),
        kind: NodeKind::Instance,
        name: "CTA".to_owned(),
        width: 140.0,
        height: 44.0,
        component_id: Some(btn_set.id.clone()),
        instance_overrides: vec![InstanceOverride {
            target_path: "Size".to_owned(),
            value: OverrideValue::Property(json!("Large")),
        }],
        ..NodeRecord::default()
    };

    let mut board = make_artboard("screen", "Direct Instances", 400.0, 400.0);
    board.children = vec![NodeId::new("card-1"), NodeId::new("card-2")];

    let card_1 = NodeRecord {
        id: NodeId::new("card-1"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        width: 300.0,
        height: 120.0,
        component_id: Some(card.id.clone()),
        instance_overrides: vec![
            InstanceOverride {
                target_path: "header/title".to_owned(),
                value: OverrideValue::Text("Pro Plan".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/label".to_owned(),
                value: OverrideValue::Text("Upgrade".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/photo".to_owned(),
                value: OverrideValue::ImageAsset("assets/pro.png".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/Glyph".to_owned(),
                value: OverrideValue::Visible(false),
            },
            InstanceOverride {
                target_path: "cta/bg-lg".to_owned(),
                value: OverrideValue::Fills(vec![solid_paint(0.0, 1.0, 0.0, 1.0, 1.0, None)]),
            },
        ],
        ..NodeRecord::default()
    };
    let card_2 = NodeRecord {
        id: NodeId::new("card-2"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        width: 300.0,
        height: 120.0,
        component_id: Some(card.id.clone()),
        instance_overrides: vec![
            InstanceOverride {
                target_path: "Title".to_owned(),
                value: OverrideValue::Text("Free Plan".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/icon".to_owned(),
                value: OverrideValue::Icon("check".to_owned()),
            },
        ],
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Direct Instances",
        vec![board.id.clone()],
        vec![
            board, btn_set, btn_sm, lbl_sm, btn_lg, lbl_lg, img_lg, ico_lg, bg_lg, card, hdr,
            hdr_title, card_cta, card_1, card_2,
        ],
    );

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("screen"),
        layout_box(0.0, 0.0, 400.0, 400.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-1"),
        layout_box(10.0, 20.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-1/header"),
        layout_box(20.0, 30.0, 280.0, 40.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-1/header/title"),
        layout_box(28.0, 36.0, 120.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-2"),
        layout_box(10.0, 160.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-2/header"),
        layout_box(25.0, 175.0, 280.0, 40.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-2/header/title"),
        layout_box(37.0, 185.0, 120.0, 20.0),
    );

    let result = project_to_inspector_v1(&doc, &layout, &ProjectionOptions::default())
        .expect("direct instance projection succeeds");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let cards = parsed["artboards"][0]["children"]
        .as_array()
        .expect("cards");
    assert_eq!(cards.len(), 2);

    let c1_hdr = &cards[0]["children"][0];
    assert_eq!(c1_hdr["x"], 10.0);
    assert_eq!(c1_hdr["y"], 10.0);
    assert_eq!(c1_hdr["children"][0]["text"], "Pro Plan");
    assert_eq!(c1_hdr["children"][0]["x"], 8.0);
    assert_eq!(c1_hdr["children"][0]["y"], 6.0);

    let c1_cta_children = cards[0]["children"][1]["children"]
        .as_array()
        .expect("cta1");
    assert_eq!(c1_cta_children.len(), 3);
    assert_eq!(c1_cta_children[0]["text"], "Upgrade");
    assert_eq!(c1_cta_children[1]["type"], "image");
    assert_eq!(c1_cta_children[1]["asset"], "assets/pro.png");
    assert_eq!(c1_cta_children[2]["fill"], "#00ff00");

    let c2_hdr = &cards[1]["children"][0];
    assert_eq!(c2_hdr["x"], 15.0);
    assert_eq!(c2_hdr["y"], 15.0);
    assert_eq!(c2_hdr["children"][0]["text"], "Free Plan");
    assert_eq!(c2_hdr["children"][0]["x"], 12.0);
    assert_eq!(c2_hdr["children"][0]["y"], 10.0);
    assert_ne!(c1_hdr["children"][0]["id"], c2_hdr["children"][0]["id"]);

    let c2_cta_children = cards[1]["children"][1]["children"]
        .as_array()
        .expect("cta2");
    assert_eq!(c2_cta_children.len(), 4);
    assert_eq!(c2_cta_children[0]["text"], "Large");
    assert_eq!(c2_cta_children[1]["asset"], "assets/default.png");
    assert_eq!(c2_cta_children[3]["fill"], "#ff0000");

    let mut cyc_board = make_artboard("cyc-board", "Cyclic", 200.0, 200.0);
    cyc_board.children = vec![NodeId::new("top-inst")];
    let top_inst = NodeRecord {
        id: NodeId::new("top-inst"),
        parent: Some(cyc_board.id.clone()),
        kind: NodeKind::Instance,
        width: 100.0,
        height: 100.0,
        component_id: Some(NodeId::new("comp-a")),
        ..NodeRecord::default()
    };
    let comp_a = NodeRecord {
        id: NodeId::new("comp-a"),
        kind: NodeKind::Component,
        children: vec![NodeId::new("inst-b")],
        ..NodeRecord::default()
    };
    let inst_b = NodeRecord {
        id: NodeId::new("inst-b"),
        parent: Some(comp_a.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(NodeId::new("comp-b")),
        ..NodeRecord::default()
    };
    let comp_b = NodeRecord {
        id: NodeId::new("comp-b"),
        kind: NodeKind::Component,
        children: vec![NodeId::new("inst-a")],
        ..NodeRecord::default()
    };
    let inst_a = NodeRecord {
        id: NodeId::new("inst-a"),
        parent: Some(comp_b.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(NodeId::new("comp-a")),
        ..NodeRecord::default()
    };
    let cyc_doc = make_doc_with_page(
        "Cyclic Components",
        vec![cyc_board.id.clone()],
        vec![cyc_board, top_inst, comp_a, inst_b, comp_b, inst_a],
    );
    let cyc_res =
        project_to_inspector_v1(&cyc_doc, &BTreeMap::new(), &ProjectionOptions::default())
            .expect("cyclic component graph terminates cleanly");
    assert!(cyc_res.warnings.iter().any(|w| w.contains("cyclic")));
    validate_inspector_v1_json(cyc_res.json.as_bytes()).expect("valid");
}

#[test]
fn deep_chain_3000_levels_enforces_depth_limit_iteratively_without_overflow() {
    let total_children = 3_000usize;
    let mut nodes = Vec::with_capacity(total_children + 1);
    let mut root = make_artboard("root", "Very Deep", 200.0, 200.0);
    root.children = vec![NodeId::new("d1")];
    nodes.push(root);
    for d in 1..=total_children {
        let mut n = NodeRecord {
            id: NodeId::new(format!("d{d}")),
            parent: Some(NodeId::new(if d == 1 {
                "root".to_owned()
            } else {
                format!("d{}", d - 1)
            })),
            kind: NodeKind::Frame,
            width: 50.0,
            height: 50.0,
            ..NodeRecord::default()
        };
        if d < total_children {
            n.children = vec![NodeId::new(format!("d{}", d + 1))];
        }
        nodes.push(n);
    }
    let doc = make_doc_with_page("Very Deep", vec![NodeId::new("root")], nodes);
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("deep chain projects cleanly without stack overflow");
    assert_eq!(result.artboard_count, 1);
    assert_eq!(result.layer_count, MAX_INSPECTOR_DEPTH);
    assert_eq!(
        result.truncated_layers,
        total_children - MAX_INSPECTOR_DEPTH
    );
    assert!(result.warnings.iter().any(|w| w.contains("depth")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}

#[test]
fn deep_wrapper_and_6000_node_chain_bounded_by_max_nodes_without_overflow() {
    let wrapper_depth = 2_500usize;
    let chain_depth = 6_000usize;
    let mut nodes = Vec::with_capacity(wrapper_depth + chain_depth + 1);
    for w in 0..wrapper_depth {
        let next = if w + 1 < wrapper_depth {
            NodeId::new(format!("w{}", w + 1))
        } else {
            NodeId::new("deep-board")
        };
        nodes.push(NodeRecord {
            id: NodeId::new(format!("w{w}")),
            parent: (w > 0).then(|| NodeId::new(format!("w{}", w - 1))),
            kind: NodeKind::Frame,
            is_artboard: false,
            children: vec![next],
            ..NodeRecord::default()
        });
    }
    let mut board = make_artboard("deep-board", "Nested Board", 200.0, 200.0);
    board.parent = Some(NodeId::new(format!("w{}", wrapper_depth - 1)));
    board.children = vec![NodeId::new("c1")];
    nodes.push(board);
    for c in 1..=chain_depth {
        let mut n = NodeRecord {
            id: NodeId::new(format!("c{c}")),
            parent: Some(NodeId::new(if c == 1 {
                "deep-board".to_owned()
            } else {
                format!("c{}", c - 1)
            })),
            kind: NodeKind::Frame,
            width: 40.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        if c < chain_depth {
            n.children = vec![NodeId::new(format!("c{}", c + 1))];
        }
        nodes.push(n);
    }

    let doc = make_doc_with_page("Deep Wrapped", vec![NodeId::new("w0")], nodes);
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("deep wrapper and deep subtree project cleanly");
    assert_eq!(result.artboard_count, 1);
    assert_eq!(result.layer_count, MAX_INSPECTOR_DEPTH);
    assert_eq!(result.truncated_layers, MAX_NODES);
    assert!(result.warnings.iter().any(|w| w.contains("depth")));
    assert!(result.warnings.iter().any(|w| w.contains("at least")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}

#[test]
fn section_nested_artboard_uses_canonical_occ_and_rejects_colliding_source_alias() {
    let section = NodeRecord {
        id: NodeId::new("sec-1"),
        kind: NodeKind::Section,
        name: "Section".to_owned(),
        children: vec![NodeId::new("board-1")],
        ..NodeRecord::default()
    };
    let mut board = make_artboard("board-1", "Nested Screen", 360.0, 640.0);
    board.parent = Some(section.id.clone());
    board.children = vec![NodeId::new("child-a"), NodeId::new("child-b")];

    let child_a = NodeRecord {
        id: NodeId::new("child-a"),
        source_id: Some(SourceId::new_unchecked("child-b")),
        parent: Some(board.id.clone()),
        kind: NodeKind::Text,
        transform: Transform2D {
            m02: 5.0,
            m12: 6.0,
            ..Transform2D::identity()
        },
        text: Some(TextData {
            content: "Original A".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let child_b = NodeRecord {
        id: NodeId::new("child-b"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Original B".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Section Artboard",
        vec![section.id.clone()],
        vec![section, board, child_a, child_b.clone()],
    );

    let instances = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("sec-1/board-1"),
        layout_box(100.0, 50.0, 360.0, 640.0),
    );
    layout.insert(
        OccurrenceId::new("sec-1/board-1/child-a"),
        layout_box(120.0, 80.0, 100.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("sec-1/board-1/child-b"),
        layout_box(120.0, 120.0, 100.0, 20.0),
    );

    let resolved = ResolvedView {
        instances,
        layout: layout.clone(),
        ..ResolvedView::default()
    };
    let result = project_resolved_to_inspector_v1(&doc, &resolved, &ProjectionOptions::default())
        .expect("section nested artboard projects");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    assert_eq!(parsed["artboards"][0]["x"], 100.0);
    assert_eq!(parsed["artboards"][0]["y"], 50.0);
    let children = parsed["artboards"][0]["children"].as_array().expect("arr");
    assert_eq!(children[0]["text"], "Original A");
    assert_eq!(children[0]["x"], 20.0);
    assert_eq!(children[0]["y"], 30.0);
    assert_eq!(children[1]["text"], "Original B");
    assert_eq!(children[1]["x"], 20.0);
    assert_eq!(children[1]["y"], 70.0);

    let mut hijacked_b = child_b;
    if let Some(t) = &mut hijacked_b.text {
        t.content = "Resolved B".to_owned();
    }
    let mut partial_instances = BTreeMap::new();
    partial_instances.insert(
        OccurrenceId::new("sec-1/board-1/child-b"),
        ExpandedInstance {
            occurrence_id: OccurrenceId::new("sec-1/board-1/child-b"),
            source_node_id: NodeId::new("child-b"),
            component_id: None,
            parent: Some(OccurrenceId::new("sec-1/board-1")),
            children: Vec::new(),
            effective_node: hijacked_b,
        },
    );
    let partial_resolved = ResolvedView {
        instances: partial_instances,
        layout: layout.clone(),
        ..ResolvedView::default()
    };
    let partial_res =
        project_resolved_to_inspector_v1(&doc, &partial_resolved, &ProjectionOptions::default())
            .expect("partial resolved projects without alias hijack");
    validate_inspector_v1_json(partial_res.json.as_bytes()).expect("valid");
    let partial_parsed: Value = serde_json::from_str(&partial_res.json).expect("json");
    let partial_children = partial_parsed["artboards"][0]["children"]
        .as_array()
        .expect("arr");
    assert_eq!(partial_children[0]["text"], "Original A");
    assert_eq!(partial_children[1]["text"], "Resolved B");

    let mut layout_without_a = layout;
    layout_without_a.remove(&OccurrenceId::new("sec-1/board-1/child-a"));
    let no_a_res = project_to_inspector_v1(&doc, &layout_without_a, &ProjectionOptions::default())
        .expect("missing canonical box does not steal colliding sibling box");
    validate_inspector_v1_json(no_a_res.json.as_bytes()).expect("valid");
    let no_a_parsed: Value = serde_json::from_str(&no_a_res.json).expect("json");
    let no_a_children = no_a_parsed["artboards"][0]["children"]
        .as_array()
        .expect("arr");
    assert_eq!(no_a_children[0]["x"], 5.0);
    assert_eq!(no_a_children[0]["y"], 6.0);
    assert_eq!(no_a_children[1]["x"], 20.0);
    assert_eq!(no_a_children[1]["y"], 70.0);
}

#[test]
fn direct_instance_inherits_component_properties_and_substitutes_slots() {
    let comp_card = NodeRecord {
        id: NodeId::new("comp-card"),
        kind: NodeKind::Component,
        name: "Card".to_owned(),
        width: 240.0,
        height: 120.0,
        fills: vec![solid_paint(0.2, 0.4, 0.8, 1.0, 1.0, None)],
        corner_radii: CornerRadii::uniform(12.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 8.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("slot-header"), NodeId::new("body-wrap")],
        ..NodeRecord::default()
    };
    let slot_header = NodeRecord {
        id: NodeId::new("slot-header"),
        parent: Some(comp_card.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("header".to_owned()),
        text: Some(TextData {
            content: "Default Header".to_owned(),
            default_style: TextStyle {
                font_size: 16.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let body_wrap = NodeRecord {
        id: NodeId::new("body-wrap"),
        parent: Some(comp_card.id.clone()),
        kind: NodeKind::Frame,
        width: 208.0,
        height: 40.0,
        children: vec![NodeId::new("slot-body")],
        ..NodeRecord::default()
    };
    let slot_body = NodeRecord {
        id: NodeId::new("slot-body"),
        parent: Some(body_wrap.id.clone()),
        kind: NodeKind::Rectangle,
        slot_name: Some("body".to_owned()),
        width: 40.0,
        height: 20.0,
        fills: vec![solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };

    let mut board = make_artboard("screen", "Slots", 400.0, 300.0);
    board.children = vec![NodeId::new("my-card")];

    let my_card = NodeRecord {
        id: NodeId::new("my-card"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(comp_card.id.clone()),
        children: vec![
            NodeId::new("custom-header"),
            NodeId::new("custom-body"),
            NodeId::new("extra-footer"),
        ],
        ..NodeRecord::default()
    };
    let custom_header = NodeRecord {
        id: NodeId::new("custom-header"),
        parent: Some(my_card.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("header".to_owned()),
        text: Some(TextData {
            content: "Custom Title".to_owned(),
            default_style: TextStyle {
                font_size: 18.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let custom_body = NodeRecord {
        id: NodeId::new("custom-body"),
        parent: Some(my_card.id.clone()),
        kind: NodeKind::Rectangle,
        slot_name: Some("body".to_owned()),
        width: 60.0,
        height: 24.0,
        fills: vec![solid_paint(0.0, 1.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };
    let extra_footer = NodeRecord {
        id: NodeId::new("extra-footer"),
        parent: Some(my_card.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("footer".to_owned()),
        text: Some(TextData {
            content: "Trailing Slot".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Direct Inheritance and Slots",
        vec![board.id.clone()],
        vec![
            board,
            comp_card,
            slot_header,
            body_wrap,
            slot_body,
            my_card,
            custom_header,
            custom_body,
            extra_footer,
        ],
    );

    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("direct instance inherits properties and substitutes slots");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let card_json = &parsed["artboards"][0]["children"][0];

    assert_eq!(card_json["width"], 240.0);
    assert_eq!(card_json["height"], 120.0);
    assert_eq!(card_json["fill"], "#3366cc");
    assert_eq!(card_json["radius"], 12.0);
    assert_eq!(card_json["layout"], "column");
    assert_eq!(card_json["gap"], 8.0);
    assert_eq!(card_json["padding"], 16.0);

    let card_children = card_json["children"].as_array().expect("card children");
    assert_eq!(card_children.len(), 3);
    assert_eq!(card_children[0]["text"], "Custom Title");
    assert_eq!(card_children[1]["children"][0]["fill"], "#00ff00");
    assert_eq!(card_children[2]["text"], "Trailing Slot");
}

#[test]
fn align_self_text_sibling_offset_mismatch_and_reverse_z_paint_order() {
    let mut board = make_artboard("board", "Stack Edge Cases", 500.0, 500.0);
    board.children = vec![
        NodeId::new("align-self-row"),
        NodeId::new("text-sibling-row"),
        NodeId::new("reverse-z-row"),
    ];

    let align_self_row = NodeRecord {
        id: NodeId::new("align-self-row"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 60.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            padding: Padding::uniform(10.0),
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("centered-child")],
        ..NodeRecord::default()
    };
    let centered_child = NodeRecord {
        id: NodeId::new("centered-child"),
        parent: Some(align_self_row.id.clone()),
        kind: NodeKind::Rectangle,
        width: 40.0,
        height: 20.0,
        align_self: Some(Align::Center),
        ..NodeRecord::default()
    };

    let text_sibling_row = NodeRecord {
        id: NodeId::new("text-sibling-row"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 300.0,
        height: 40.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            padding: Padding::uniform(8.0),
            ..AutoLayout::default()
        }),
        children: vec![
            NodeId::new("fixed-text"),
            NodeId::new("after-text"),
            NodeId::new("no-box-child"),
        ],
        ..NodeRecord::default()
    };
    let fixed_text = NodeRecord {
        id: NodeId::new("fixed-text"),
        parent: Some(text_sibling_row.id.clone()),
        kind: NodeKind::Text,
        width: 120.0,
        height: 20.0,
        text: Some(TextData {
            content: "Hi".to_owned(),
            default_style: TextStyle {
                font_size: 16.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let after_text = NodeRecord {
        id: NodeId::new("after-text"),
        parent: Some(text_sibling_row.id.clone()),
        kind: NodeKind::Rectangle,
        width: 40.0,
        height: 20.0,
        ..NodeRecord::default()
    };
    let no_box_child = NodeRecord {
        id: NodeId::new("no-box-child"),
        parent: Some(text_sibling_row.id.clone()),
        kind: NodeKind::Rectangle,
        width: 24.0,
        height: 20.0,
        transform: Transform2D {
            m02: 190.0,
            m12: 8.0,
            ..Transform2D::identity()
        },
        ..NodeRecord::default()
    };

    let reverse_z_row = NodeRecord {
        id: NodeId::new("reverse-z-row"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 60.0,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 4.0,
            padding: Padding::uniform(10.0),
            reverse_z_index: true,
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("rz-first"), NodeId::new("rz-second")],
        ..NodeRecord::default()
    };
    let rz_first = NodeRecord {
        id: NodeId::new("rz-first"),
        parent: Some(reverse_z_row.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        fills: vec![solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };
    let rz_second = NodeRecord {
        id: NodeId::new("rz-second"),
        parent: Some(reverse_z_row.id.clone()),
        kind: NodeKind::Rectangle,
        width: 30.0,
        height: 30.0,
        fills: vec![solid_paint(0.0, 0.0, 1.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Stack Edge Cases",
        vec![board.id.clone()],
        vec![
            board,
            align_self_row,
            centered_child,
            text_sibling_row,
            fixed_text,
            after_text,
            no_box_child,
            reverse_z_row,
            rz_first,
            rz_second,
        ],
    );

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("board"),
        layout_box(0.0, 0.0, 500.0, 500.0),
    );
    layout.insert(
        OccurrenceId::new("board/align-self-row"),
        layout_box(10.0, 10.0, 200.0, 60.0),
    );
    layout.insert(
        OccurrenceId::new("board/align-self-row/centered-child"),
        layout_box(20.0, 30.0, 40.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("board/text-sibling-row"),
        layout_box(10.0, 90.0, 300.0, 40.0),
    );
    layout.insert(
        OccurrenceId::new("board/text-sibling-row/fixed-text"),
        layout_box(18.0, 98.0, 120.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("board/text-sibling-row/after-text"),
        layout_box(146.0, 98.0, 40.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("board/reverse-z-row"),
        layout_box(10.0, 150.0, 200.0, 60.0),
    );
    layout.insert(
        OccurrenceId::new("board/reverse-z-row/rz-first"),
        layout_box(20.0, 160.0, 30.0, 30.0),
    );
    layout.insert(
        OccurrenceId::new("board/reverse-z-row/rz-second"),
        layout_box(54.0, 160.0, 30.0, 30.0),
    );

    let result = project_to_inspector_v1(&doc, &layout, &ProjectionOptions::default()).expect("ok");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let children = parsed["artboards"][0]["children"].as_array().expect("arr");

    assert!(children[0].get("layout").is_none());
    assert_eq!(children[0]["children"][0]["x"], 10.0);
    assert_eq!(children[0]["children"][0]["y"], 20.0);

    assert!(children[1].get("layout").is_none());
    assert_eq!(children[1]["children"][0]["x"], 8.0);
    assert_eq!(children[1]["children"][0]["y"], 8.0);
    assert_eq!(children[1]["children"][1]["x"], 136.0);
    assert_eq!(children[1]["children"][1]["y"], 8.0);
    assert_eq!(children[1]["children"][2]["x"], 190.0);
    assert_eq!(children[1]["children"][2]["y"], 8.0);

    assert!(children[2].get("layout").is_none());
    let rz_children = children[2]["children"].as_array().expect("rz children");
    assert_eq!(rz_children.len(), 2);
    assert_eq!(rz_children[0]["id"], "rz-second");
    assert_eq!(rz_children[0]["x"], 44.0);
    assert_eq!(rz_children[0]["y"], 10.0);
    assert_eq!(rz_children[1]["id"], "rz-first");
    assert_eq!(rz_children[1]["x"], 10.0);
    assert_eq!(rz_children[1]["y"], 10.0);
}

#[test]
fn wide_hidden_component_instances_bounded_by_traversal_work_budget() {
    let hidden_count = 200usize;
    let instance_count = 200usize;
    let mut comp = NodeRecord {
        id: NodeId::new("hidden-heavy"),
        kind: NodeKind::Component,
        width: 50.0,
        height: 50.0,
        ..NodeRecord::default()
    };
    let mut nodes = Vec::with_capacity(hidden_count + instance_count + 2);
    for h in 0..hidden_count {
        let hid = NodeId::new(format!("h-{h}"));
        comp.children.push(hid.clone());
        nodes.push(NodeRecord {
            id: hid,
            parent: Some(comp.id.clone()),
            kind: NodeKind::Rectangle,
            visible: false,
            width: 4.0,
            height: 4.0,
            ..NodeRecord::default()
        });
    }
    let comp_id = comp.id.clone();
    nodes.push(comp);

    let mut board = make_artboard("board", "Wide Hidden", 400.0, 400.0);
    for i in 0..instance_count {
        let iid = NodeId::new(format!("inst-{i}"));
        board.children.push(iid.clone());
        nodes.push(NodeRecord {
            id: iid,
            parent: Some(board.id.clone()),
            kind: NodeKind::Instance,
            width: 50.0,
            height: 50.0,
            component_id: Some(comp_id.clone()),
            ..NodeRecord::default()
        });
    }
    let board_id = board.id.clone();
    nodes.push(board);

    let doc = make_doc_with_page("Wide Hidden", vec![board_id], nodes);
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("bounded work budget succeeds cleanly");
    assert_eq!(result.artboard_count, 1);
    assert!(result.layer_count < instance_count);
    assert!(result.warnings.iter().any(|w| w.contains("work budget")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}

#[test]
fn direct_slot_hidden_wrapper_no_leak_and_empty_array_override_clears_slot() {
    let comp = NodeRecord {
        id: NodeId::new("comp-slot-edge"),
        kind: NodeKind::Component,
        name: "SlotEdge".to_owned(),
        width: 200.0,
        height: 100.0,
        children: vec![
            NodeId::new("hidden-wrap"),
            NodeId::new("clearable-slot"),
            NodeId::new("outer-slot"),
            NodeId::new("kept-label"),
        ],
        ..NodeRecord::default()
    };
    let outer_slot = NodeRecord {
        id: NodeId::new("outer-slot"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Frame,
        slot_name: Some("outer".to_owned()),
        width: 100.0,
        height: 40.0,
        children: vec![NodeId::new("nested-inner-slot")],
        ..NodeRecord::default()
    };
    let nested_inner_slot = NodeRecord {
        id: NodeId::new("nested-inner-slot"),
        parent: Some(outer_slot.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("inner".to_owned()),
        text: Some(TextData {
            content: "Default Inner".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let hidden_wrap = NodeRecord {
        id: NodeId::new("hidden-wrap"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Frame,
        visible: false,
        width: 100.0,
        height: 40.0,
        children: vec![NodeId::new("hidden-slot")],
        ..NodeRecord::default()
    };
    let hidden_slot = NodeRecord {
        id: NodeId::new("hidden-slot"),
        parent: Some(hidden_wrap.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("secret".to_owned()),
        text: Some(TextData {
            content: "Hidden Default".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let clearable_slot = NodeRecord {
        id: NodeId::new("clearable-slot"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("badge".to_owned()),
        text: Some(TextData {
            content: "Default Badge".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let kept_label = NodeRecord {
        id: NodeId::new("kept-label"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Always Visible".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let mut board = make_artboard("screen", "Slot Edge", 300.0, 200.0);
    board.children = vec![NodeId::new("inst-slot-edge")];
    let inst = NodeRecord {
        id: NodeId::new("inst-slot-edge"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(comp.id.clone()),
        children: vec![NodeId::new("secret-fill"), NodeId::new("inner-fill")],
        instance_overrides: vec![
            InstanceOverride {
                target_path: "slot:badge".to_owned(),
                value: OverrideValue::Property(json!([])),
            },
            InstanceOverride {
                target_path: "slot:outer".to_owned(),
                value: OverrideValue::Property(json!([])),
            },
        ],
        ..NodeRecord::default()
    };
    let secret_fill = NodeRecord {
        id: NodeId::new("secret-fill"),
        parent: Some(inst.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("secret".to_owned()),
        text: Some(TextData {
            content: "Leaked Secret".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let inner_fill = NodeRecord {
        id: NodeId::new("inner-fill"),
        parent: Some(inst.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("inner".to_owned()),
        text: Some(TextData {
            content: "Retained Inner Fill".to_owned(),
            default_style: TextStyle {
                font_size: 13.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Slot Edge",
        vec![board.id.clone()],
        vec![
            board,
            comp,
            hidden_wrap,
            hidden_slot,
            clearable_slot,
            outer_slot,
            nested_inner_slot,
            kept_label,
            inst,
            secret_fill,
            inner_fill,
        ],
    );

    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("slot edge cases project cleanly");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let inst_children = parsed["artboards"][0]["children"][0]["children"]
        .as_array()
        .expect("inst children");
    assert_eq!(inst_children.len(), 2);
    assert_eq!(inst_children[0]["text"], "Always Visible");
    assert_eq!(inst_children[1]["text"], "Retained Inner Fill");
}

#[test]
fn wide_component_set_variant_scan_bounded_by_work_budget() {
    let variant_count = 200usize;
    let instance_count = 200usize;
    let mut set_node = NodeRecord {
        id: NodeId::new("huge-set"),
        kind: NodeKind::ComponentSet,
        name: "HugeSet".to_owned(),
        ..NodeRecord::default()
    };
    let mut nodes = Vec::with_capacity(variant_count + instance_count + 2);
    for v in 0..variant_count {
        let vid = NodeId::new(format!("var-{v}"));
        set_node.children.push(vid.clone());
        nodes.push(NodeRecord {
            id: vid,
            parent: Some(set_node.id.clone()),
            kind: NodeKind::Component,
            name: format!("Size=V{v}"),
            width: 40.0,
            height: 20.0,
            ..NodeRecord::default()
        });
    }
    let set_id = set_node.id.clone();
    nodes.push(set_node);

    let mut board = make_artboard("board", "Wide Variants", 400.0, 400.0);
    for i in 0..instance_count {
        let iid = NodeId::new(format!("inst-v-{i}"));
        board.children.push(iid.clone());
        nodes.push(NodeRecord {
            id: iid,
            parent: Some(board.id.clone()),
            kind: NodeKind::Instance,
            component_id: Some(set_id.clone()),
            instance_overrides: vec![InstanceOverride {
                target_path: "Size".to_owned(),
                value: OverrideValue::Property(json!(format!("V{}", variant_count - 1))),
            }],
            ..NodeRecord::default()
        });
    }
    let board_id = board.id.clone();
    nodes.push(board);

    let doc = make_doc_with_page("Wide Variants", vec![board_id], nodes);
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("wide variant scan stays bounded");
    assert_eq!(result.artboard_count, 1);
    assert!(result.warnings.iter().any(|w| w.contains("work budget")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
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

#[test]
fn project_to_inspector_v1_compacts_pretty_output_exceeding_byte_cap() {
    let count = 256usize;
    let body = "a".repeat(4_000);
    let mut board = make_artboard("b", "B", 100.0, 100.0);
    board.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        ..AutoLayout::default()
    });
    let mut nodes = Vec::with_capacity(count + 1);
    for i in 0..count {
        let id = NodeId::new(format!("t{i:03}"));
        board.children.push(id.clone());
        nodes.push(NodeRecord {
            id,
            parent: Some(board.id.clone()),
            kind: NodeKind::Text,
            text: Some(TextData {
                content: body.clone(),
                default_style: TextStyle {
                    font_size: 14.0,
                    color: Some(ColorRgba::new(
                        17.0 / 255.0,
                        34.0 / 255.0,
                        51.0 / 255.0,
                        1.0,
                    )),
                    ..TextStyle::default()
                },
                ..TextData::default()
            }),
            ..NodeRecord::default()
        });
    }
    let board_id = board.id.clone();
    nodes.push(board);
    let doc = make_doc_with_page("Compact", vec![board_id], nodes);

    let opts = ProjectionOptions {
        pretty: true,
        ..ProjectionOptions::default()
    };
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &opts).expect("compacts cleanly");
    assert!(result.json.len() <= MAX_INSPECTOR_JSON_BYTES);
    assert!(!result.json.contains('\n'));
    assert_eq!(result.truncated_layers, 0);
    assert_eq!(result.layer_count, count);
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("emitted compact JSON instead"))
    );
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let pretty_len = serde_json::to_string_pretty(&parsed).expect("pretty").len();
    assert!(pretty_len > MAX_INSPECTOR_JSON_BYTES);
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}

#[test]
fn project_to_inspector_v1_prunes_deterministically_over_byte_cap() {
    let count = 270usize;
    let body = "a".repeat(4_096);
    let mut board = make_artboard("b", "B", 100.0, 100.0);
    board.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        ..AutoLayout::default()
    });
    let mut nodes = Vec::with_capacity(count + 1);
    for i in 0..count {
        let id = NodeId::new(format!("p{i:03}"));
        board.children.push(id.clone());
        nodes.push(NodeRecord {
            id,
            parent: Some(board.id.clone()),
            kind: NodeKind::Text,
            text: Some(TextData {
                content: body.clone(),
                default_style: TextStyle {
                    font_size: 14.0,
                    ..TextStyle::default()
                },
                ..TextData::default()
            }),
            ..NodeRecord::default()
        });
    }
    let board_id = board.id.clone();
    nodes.push(board);
    let doc = make_doc_with_page("Prune", vec![board_id], nodes);

    let res1 = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("prunes cleanly");
    let res2 = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("prunes deterministically");

    assert!(res1.json.len() <= MAX_INSPECTOR_JSON_BYTES);
    assert!(res1.truncated_layers > 0);
    assert!(res1.layer_count < count);
    assert_eq!(res1.layer_count + res1.truncated_layers, count);
    assert!(
        res1.warnings
            .iter()
            .any(|w| w.contains("pruned") && w.contains("byte limit"))
    );
    validate_inspector_v1_json(res1.json.as_bytes()).expect("valid");
    assert_eq!(res1.json, res2.json);
    assert_eq!(res1.truncated_layers, res2.truncated_layers);
    assert_eq!(res1.layer_count, res2.layer_count);
    assert_eq!(res1.warnings, res2.warnings);
}
