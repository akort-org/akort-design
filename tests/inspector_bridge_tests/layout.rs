use std::collections::BTreeMap;

use akort_design::inspector_bridge::{
    ProjectionOptions, project_resolved_to_inspector_v1, project_to_inspector_v1,
    validate_inspector_v1_json,
};
use akort_design::ir::{
    Align, AutoLayout, ExpandedInstance, Justify, LayoutMode, NodeId, NodeKind, NodeRecord,
    OccurrenceId, Padding, ResolvedView, SourceId, TextData, TextStyle, Transform2D,
};
use akort_design::scene::expand_scene;
use serde_json::Value;

use crate::common::{layout_box, make_artboard, make_doc_with_page, solid_paint};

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
