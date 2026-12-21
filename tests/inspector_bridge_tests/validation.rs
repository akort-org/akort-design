use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::inspector_bridge::{
    ProjectionOptions, project_to_inspector_v1, validate_inspector_v1_json,
};
use akort_design::ir::{
    AutoLayout, ColorRgba, LayoutMode, NodeId, NodeKind, NodeRecord, TextData, TextStyle,
};
use akort_design::limits::{
    MAX_ARTBOARDS, MAX_INSPECTOR_DEPTH, MAX_INSPECTOR_JSON_BYTES, MAX_NODES,
};
use serde_json::{Value, json};

use crate::common::{assert_invalid, make_artboard, make_doc_with_page};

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

#[test]
fn validator_handles_key_order_nulls_depth_boundary_and_trailing_bytes() {
    let reordered = r##"{
        "artboards": [{
            "children": [{
                "height": 20,
                "width": 40,
                "y": 8,
                "x": 4,
                "fill": "$surface",
                "id": "r1",
                "type": "rect"
            }],
            "fill": "$surface",
            "height": 100,
            "width": 200,
            "id": "a1"
        }],
        "tokens": { "colors": { "surface": "#112233" } },
        "schema_version": 1
    }"##;
    validate_inspector_v1_json(reordered.as_bytes())
        .expect("arbitrary key order with forward token and rect field refs is valid");

    let fig_null =
        r#"{"schema_version":1,"fig":null,"artboards":[{"id":"a1","width":10,"height":10}]}"#;
    validate_inspector_v1_json(fig_null.as_bytes()).expect("fig: null is valid");

    let frame_children_null = r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"frame","id":"f1","width":10,"height":10,"children":null}]}]}"#;
    validate_inspector_v1_json(frame_children_null.as_bytes())
        .expect("children: null on frame is valid");

    let tokens_null =
        r#"{"schema_version":1,"tokens":null,"artboards":[{"id":"a1","width":10,"height":10}]}"#;
    assert!(validate_inspector_v1_json(tokens_null.as_bytes()).is_err());

    let rect_children_null = r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"rect","id":"r1","width":10,"height":10,"children":null}]}]}"#;
    assert!(validate_inspector_v1_json(rect_children_null.as_bytes()).is_err());

    let mut depth_16_empty = json!({
        "type": "frame",
        "id": format!("d{MAX_INSPECTOR_DEPTH}"),
        "width": 10,
        "height": 10,
        "children": []
    });
    for d in (1..MAX_INSPECTOR_DEPTH).rev() {
        depth_16_empty = json!({
            "type": "frame",
            "id": format!("d{d}"),
            "width": 10,
            "height": 10,
            "children": [depth_16_empty]
        });
    }
    let at_depth_16 = serde_json::to_vec(&json!({
        "schema_version": 1,
        "artboards": [{ "id": "a1", "width": 10, "height": 10, "children": [depth_16_empty] }]
    }))
    .expect("serialize");
    validate_inspector_v1_json(&at_depth_16).expect("empty children array at depth 16 is valid");

    let mut depth_16_non_empty = json!({
        "type": "frame",
        "id": format!("d{MAX_INSPECTOR_DEPTH}"),
        "width": 10,
        "height": 10,
        "children": [{ "type": "rect", "id": "too-deep", "width": 1, "height": 1 }]
    });
    for d in (1..MAX_INSPECTOR_DEPTH).rev() {
        depth_16_non_empty = json!({
            "type": "frame",
            "id": format!("d{d}"),
            "width": 10,
            "height": 10,
            "children": [depth_16_non_empty]
        });
    }
    assert_invalid(json!({
        "schema_version": 1,
        "artboards": [{ "id": "a1", "width": 10, "height": 10, "children": [depth_16_non_empty] }]
    }));

    let trailing =
        br#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10}]} trailing"#;
    assert!(validate_inspector_v1_json(trailing).is_err());

    for non_object in ["[]", r#""text""#, "42", "true", "null"] {
        assert!(
            validate_inspector_v1_json(non_object.as_bytes()).is_err(),
            "expected non-object root to fail: {non_object}"
        );
    }

    validate_inspector_v1_json(
        br#"{"schema_version":1.0,"artboards":[{"id":"a1","width":10,"height":10}]}"#,
    )
    .expect("schema_version: 1.0 is valid");
    for bad_ver in [
        r#"{"schema_version":-1,"artboards":[{"id":"a1","width":10,"height":10}]}"#,
        r#"{"schema_version":null,"artboards":[{"id":"a1","width":10,"height":10}]}"#,
    ] {
        assert!(
            validate_inspector_v1_json(bad_ver.as_bytes()).is_err(),
            "expected invalid schema_version to fail: {bad_ver}"
        );
    }

    for bad_tokens_null in [
        r#"{"schema_version":1,"tokens":{"colors":null},"artboards":[{"id":"a1","width":10,"height":10}]}"#,
        r#"{"schema_version":1,"tokens":{"spacing":null},"artboards":[{"id":"a1","width":10,"height":10}]}"#,
        r#"{"schema_version":1,"tokens":{"font_sizes":null},"artboards":[{"id":"a1","width":10,"height":10}]}"#,
    ] {
        assert!(
            validate_inspector_v1_json(bad_tokens_null.as_bytes()).is_err(),
            "expected null token group to fail: {bad_tokens_null}"
        );
    }

    for bad_req_null in [
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":null,"height":10}]}"#,
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":null}]}"#,
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"rect","id":"r1","width":null,"height":10}]}]}"#,
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"rect","id":"r1","width":10,"height":null}]}]}"#,
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"text","id":"t1","text":"hi","font_size":null}]}]}"#,
    ] {
        assert!(
            validate_inspector_v1_json(bad_req_null.as_bytes()).is_err(),
            "expected null required numeric field to fail: {bad_req_null}"
        );
    }

    let nullable_artboard = r#"{"schema_version":1,"artboards":[{"id":"a1","name":null,"x":null,"y":null,"width":10,"height":10,"fill":null,"layout":null,"gap":null,"padding":null}]}"#;
    validate_inspector_v1_json(nullable_artboard.as_bytes())
        .expect("nullable artboard fields set to null are valid");

    for leaf_empty_children in [
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"rect","id":"r1","width":10,"height":10,"children":[]}]}]}"#,
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"text","id":"t1","text":"hi","font_size":12,"children":[]}]}]}"#,
        r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"image","id":"i1","width":10,"height":10,"asset":"a.png","children":[]}]}]}"#,
    ] {
        assert!(
            validate_inspector_v1_json(leaf_empty_children.as_bytes()).is_err(),
            "expected empty children on leaf layer to fail: {leaf_empty_children}"
        );
    }

    let dup_schema_ver = r#"{"schema_version":"bad","schema_version":1,"artboards":[{"id":"a1","width":10,"height":10}]}"#;
    validate_inspector_v1_json(dup_schema_ver.as_bytes())
        .expect("duplicate schema_version uses last-write-wins");

    let mut color_entries: Vec<String> =
        (0..256).map(|i| format!(r##""c{i}":"#112233""##)).collect();
    color_entries.push(r##""c0":"#abcdef""##.to_owned());
    let dup_color_at_max = format!(
        r#"{{"schema_version":1,"tokens":{{"colors":{{{}}}}},"artboards":[{{"id":"a1","width":10,"height":10}}]}}"#,
        color_entries.join(",")
    );
    validate_inspector_v1_json(dup_color_at_max.as_bytes())
        .expect("duplicate color token key in 256-entry group overwrites");

    let bad_layout = r#"{"schema_version":1,"artboards":[{"id":"a1","width":10,"height":10,"children":[{"type":"frame","id":"f1","width":10,"height":10,"layout":123}]}]}"#;
    let err = validate_inspector_v1_json(bad_layout.as_bytes())
        .expect_err("numeric layout must fail")
        .to_string();
    assert!(
        err.contains("layout") && err.contains("f1"),
        "expected layout error mentioning layer id f1, got: {err}"
    );
}
