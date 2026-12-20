use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::inspector_bridge::{
    InspectorFigRef, ProjectionOptions, project_to_inspector_v1, validate_inspector_v1_json,
};
use akort_design::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, CornerRadii, LayoutBox, LayoutMode, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Padding, PageMeta, Paint, PaintKind, SourceId, TextData, TextStyle,
    Transform2D, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::limits::{
    MAX_ARTBOARDS, MAX_INSPECTOR_DEPTH, MAX_INSPECTOR_JSON_BYTES, MAX_NODES,
};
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
}
