use akort_design::ir::{
    Align, AutoLayout, GridPlacement, GridTrack, Justify, LayoutMode, NodeId, NodeKind, NodeRecord,
    SizingMode, StrokeAlign, TextAutoResize, TextData, TextStyle,
};

use crate::common::{make_doc, make_rect, visible_stroke};
use crate::figma_flex_rules::{
    Boxes, assert_box, auto_frame, horizontal, instance_of_comp, layout_expanded, layout_plain,
    occ, padding,
};

fn stack(mode: LayoutMode) -> AutoLayout {
    AutoLayout {
        mode,
        ..Default::default()
    }
}

fn hug(mut frame: NodeRecord) -> NodeRecord {
    frame.layout_sizing_h = SizingMode::Hug;
    frame.layout_sizing_v = SizingMode::Hug;
    frame
}

fn hug_stack(id: &str, mode: LayoutMode, (w, h): (f32, f32), children: Vec<&str>) -> NodeRecord {
    hug(auto_frame(id, w, h, stack(mode), children))
}

fn fill_main(mut node: NodeRecord, mode: LayoutMode, weight: f32) -> NodeRecord {
    node.layout_grow = weight;
    if mode == LayoutMode::Horizontal {
        node.layout_sizing_h = SizingMode::Fill;
    } else {
        node.layout_sizing_v = SizingMode::Fill;
    }
    node
}

fn stretch(mut node: NodeRecord) -> NodeRecord {
    node.align_self = Some(Align::Stretch);
    node
}

fn text(id: &str, content: &str, (w, h): (f32, f32), auto_resize: TextAutoResize) -> NodeRecord {
    let mut node = make_rect(id, 0.0, 0.0, w, h);
    node.kind = NodeKind::Text;
    node.text = Some(TextData {
        content: content.to_owned(),
        auto_resize,
        default_style: TextStyle {
            font_size: 10.0,
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    node
}

fn sidebar_with_footer(footer_h: f32, content_h: f32) -> Vec<NodeRecord> {
    let column = LayoutMode::Vertical;
    let body = auto_frame("body", 360.0, 704.0, stack(column), vec!["item"]);
    vec![
        hug_stack("root", column, (360.0, 744.0), vec!["body", "footer"]),
        fill_main(body, column, 1.0),
        make_rect("item", 0.0, 0.0, 200.0, content_h),
        make_rect("footer", 0.0, 0.0, 360.0, footer_h),
    ]
}

#[test]
fn growing_child_with_content_fills_hug_column() {
    let map = layout_plain(sidebar_with_footer(40.0, 580.0));
    assert_box(&map, "root", (0.0, 0.0, 360.0, 744.0));
    assert_box(&map, "body", (0.0, 0.0, 360.0, 704.0));
    assert_box(&map, "footer", (0.0, 704.0, 360.0, 40.0));
}

#[test]
fn growing_child_with_content_fills_hug_row() {
    let row = LayoutMode::Horizontal;
    let al = AutoLayout {
        gap: 8.0,
        align_items: Align::Center,
        ..horizontal(Justify::Start, padding(0.0, 12.0, 0.0, 12.0))
    };
    let root = hug(auto_frame("root", 440.0, 20.0, al, vec!["label", "badge"]));
    let label = hug_stack("label", row, (360.0, 16.0), vec!["name"]);
    let map = layout_plain(vec![
        root,
        fill_main(label, row, 1.0),
        make_rect("name", 0.0, 0.0, 90.0, 16.0),
        make_rect("badge", 0.0, 0.0, 48.0, 20.0),
    ]);
    assert_box(&map, "root", (0.0, 0.0, 440.0, 20.0));
    assert_box(&map, "label", (12.0, 2.0, 360.0, 16.0));
    assert_box(&map, "badge", (380.0, 0.0, 48.0, 20.0));
}

#[test]
fn edited_sibling_moves_space_to_the_growing_child() {
    let map = layout_plain(sidebar_with_footer(100.0, 580.0));
    assert_box(&map, "root", (0.0, 0.0, 360.0, 744.0));
    assert_box(&map, "body", (0.0, 0.0, 360.0, 644.0));
    assert_box(&map, "footer", (0.0, 644.0, 360.0, 100.0));
}

#[test]
fn hidden_sibling_gives_its_space_to_the_growing_child() {
    let mut nodes = sidebar_with_footer(40.0, 580.0);
    nodes[3].visible = false;
    let map = layout_plain(nodes);
    assert_box(&map, "root", (0.0, 0.0, 360.0, 744.0));
    assert_box(&map, "body", (0.0, 0.0, 360.0, 744.0));
}

#[test]
fn hidden_growing_child_lets_the_parent_hug_again() {
    let mut nodes = sidebar_with_footer(40.0, 580.0);
    nodes[1].visible = false;
    let map = layout_plain(nodes);
    assert_box(&map, "root", (0.0, 0.0, 360.0, 40.0));
    assert_box(&map, "footer", (0.0, 0.0, 360.0, 40.0));
}

#[test]
fn hug_parent_grows_when_fixed_siblings_outgrow_its_stored_size() {
    let map = layout_plain(sidebar_with_footer(900.0, 580.0));
    assert_box(&map, "root", (0.0, 0.0, 360.0, 900.0));
    assert_box(&map, "body", (0.0, 0.0, 360.0, 0.0));
    assert_box(&map, "footer", (0.0, 0.0, 360.0, 900.0));
}

#[test]
fn content_of_a_filling_child_overflows_instead_of_widening_the_parent() {
    let map = layout_plain(sidebar_with_footer(40.0, 1000.0));
    assert_box(&map, "root", (0.0, 0.0, 360.0, 744.0));
    assert_box(&map, "body", (0.0, 0.0, 360.0, 704.0));
    assert_box(&map, "item", (0.0, 0.0, 200.0, 1000.0));
    assert_box(&map, "footer", (0.0, 704.0, 360.0, 40.0));
}

fn nested_hug(content_h: f32) -> Boxes {
    let column = LayoutMode::Vertical;
    let mut pane = hug_stack("pane", column, (300.0, 460.0), vec!["list", "tail"]);
    pane.layout_grow = 1.0;
    let list = auto_frame("list", 300.0, 430.0, stack(column), vec!["row"]);
    layout_plain(vec![
        hug_stack("root", column, (300.0, 500.0), vec!["head", "pane"]),
        make_rect("head", 0.0, 0.0, 300.0, 40.0),
        pane,
        fill_main(list, column, 1.0),
        make_rect("row", 0.0, 0.0, 100.0, 20.0),
        make_rect("tail", 0.0, 0.0, 300.0, content_h),
    ])
}

#[test]
fn nested_growing_hug_parents_share_the_outer_stored_size() {
    let map = nested_hug(30.0);
    assert_box(&map, "root", (0.0, 0.0, 300.0, 500.0));
    assert_box(&map, "pane", (0.0, 40.0, 300.0, 460.0));
    assert_box(&map, "list", (0.0, 40.0, 300.0, 430.0));
    assert_box(&map, "tail", (0.0, 470.0, 300.0, 30.0));
}

#[test]
fn growing_hug_child_widens_its_hug_parent_when_its_content_outgrows_it() {
    let map = nested_hug(600.0);
    assert_box(&map, "root", (0.0, 0.0, 300.0, 640.0));
    assert_box(&map, "pane", (0.0, 40.0, 300.0, 600.0));
    assert_box(&map, "list", (0.0, 40.0, 300.0, 0.0));
}

#[test]
fn grid_track_overrides_the_stored_size_of_a_stretched_hug_parent() {
    for (track_w, track_h) in [(893.0, 856.0), (700.0, 600.0), (1000.0, 1000.0)] {
        let al = AutoLayout {
            grid_columns: vec![GridTrack::Fixed(track_w)],
            grid_rows: vec![GridTrack::Fr(1.0)],
            ..stack(LayoutMode::Grid)
        };
        let column = LayoutMode::Vertical;
        let mut pane = stretch(hug_stack(
            "pane",
            column,
            (893.0, 856.0),
            vec!["body", "foot"],
        ));
        pane.layout_grow = 1.0;
        pane.grid_placement = Some(GridPlacement::default());
        let body = auto_frame("body", 893.0, 822.0, stack(column), vec!["item"]);
        let map = layout_plain(vec![
            auto_frame("root", track_w, track_h, al, vec!["pane"]),
            pane,
            stretch(fill_main(body, column, 1.0)),
            make_rect("item", 0.0, 0.0, 200.0, 100.0),
            stretch(make_rect("foot", 0.0, 0.0, 893.0, 34.0)),
        ]);
        assert_box(&map, "pane", (0.0, 0.0, track_w, track_h));
        assert_box(&map, "body", (0.0, 0.0, track_w, track_h - 34.0));
        assert_box(&map, "foot", (0.0, track_h - 34.0, track_w, 34.0));
    }
}

fn stretched_row(parent_w: f32, parent_sizing: SizingMode) -> Boxes {
    let row = LayoutMode::Horizontal;
    let column = stack(LayoutMode::Vertical);
    let mut root = auto_frame("root", parent_w, 100.0, column, vec!["bar"]);
    root.layout_sizing_h = parent_sizing;
    let bar = stretch(hug_stack("bar", row, (400.0, 20.0), vec!["left", "right"]));
    let left = auto_frame("left", 350.0, 20.0, stack(row), vec!["dot"]);
    layout_plain(vec![
        root,
        bar,
        fill_main(left, row, 1.0),
        make_rect("dot", 0.0, 0.0, 10.0, 20.0),
        make_rect("right", 0.0, 0.0, 50.0, 20.0),
    ])
}

#[test]
fn resized_parent_overrides_the_stored_size_of_a_stretched_hug_row() {
    for width in [300.0, 600.0] {
        let map = stretched_row(width, SizingMode::Fixed);
        assert_box(&map, "bar", (0.0, 0.0, width, 20.0));
        assert_box(&map, "left", (0.0, 0.0, width - 50.0, 20.0));
        assert_box(&map, "right", (width - 50.0, 0.0, 50.0, 20.0));
    }
}

#[test]
fn stretched_hug_row_gives_its_stored_size_to_a_hugging_parent() {
    let map = stretched_row(400.0, SizingMode::Hug);
    assert_box(&map, "root", (0.0, 0.0, 400.0, 100.0));
    assert_box(&map, "right", (350.0, 0.0, 50.0, 20.0));
}

#[test]
fn growing_text_takes_the_left_over_width_in_a_hug_row() {
    let row = LayoutMode::Horizontal;
    for (content, resize) in [
        ("Hi", TextAutoResize::Height),
        (
            "A much longer label than the stored width",
            TextAutoResize::Truncate,
        ),
        ("Hi", TextAutoResize::WidthAndHeight),
    ] {
        let map = layout_plain(vec![
            hug_stack("root", row, (200.0, 12.0), vec!["t", "badge"]),
            fill_main(text("t", content, (160.0, 12.0), resize), row, 1.0),
            make_rect("badge", 0.0, 0.0, 40.0, 12.0),
        ]);
        assert_box(&map, "root", (0.0, 0.0, 200.0, 12.0));
        assert_box(&map, "t", (0.0, 0.0, 160.0, 12.0));
        assert_box(&map, "badge", (160.0, 0.0, 40.0, 12.0));
    }
}

#[test]
fn growing_children_split_the_stored_size_by_weight() {
    let row = LayoutMode::Horizontal;
    let map = layout_plain(vec![
        hug_stack("root", row, (300.0, 20.0), vec!["a", "b"]),
        fill_main(
            auto_frame("a", 200.0, 20.0, stack(row), vec!["ac"]),
            row,
            2.0,
        ),
        fill_main(
            auto_frame("b", 100.0, 20.0, stack(row), vec!["bc"]),
            row,
            1.0,
        ),
        make_rect("ac", 0.0, 0.0, 10.0, 20.0),
        make_rect("bc", 0.0, 0.0, 90.0, 20.0),
    ]);
    assert_box(&map, "a", (0.0, 0.0, 200.0, 20.0));
    assert_box(&map, "b", (200.0, 0.0, 100.0, 20.0));
}

#[test]
fn hug_parent_without_a_growing_child_ignores_its_stored_size() {
    let row = LayoutMode::Horizontal;
    let map = layout_plain(vec![
        hug_stack("root", row, (300.0, 90.0), vec!["a"]),
        make_rect("a", 0.0, 0.0, 60.0, 20.0),
    ]);
    assert_box(&map, "root", (0.0, 0.0, 60.0, 20.0));
}

#[test]
fn max_width_limits_the_stored_size_of_a_hug_row() {
    let row = LayoutMode::Horizontal;
    let mut root = hug_stack("root", row, (300.0, 20.0), vec!["g", "f"]);
    root.max_width = Some(240.0);
    let map = layout_plain(vec![
        root,
        fill_main(make_rect("g", 0.0, 0.0, 260.0, 20.0), row, 1.0),
        make_rect("f", 0.0, 0.0, 40.0, 20.0),
    ]);
    assert_box(&map, "root", (0.0, 0.0, 240.0, 20.0));
    assert_box(&map, "f", (200.0, 0.0, 40.0, 20.0));
}

#[test]
fn instance_uses_its_own_stored_size_not_the_one_of_its_component() {
    let row = LayoutMode::Horizontal;
    let mut comp = hug_stack("comp", row, (200.0, 20.0), vec!["label", "badge"]);
    comp.kind = NodeKind::Component;
    let mut inst = hug(instance_of_comp(0.0, 0.0, 320.0, 20.0));
    inst.auto_layout = Some(stack(row));
    let label = auto_frame("label", 160.0, 20.0, stack(row), vec!["dot"]);
    let mut doc = make_doc(
        vec!["inst"],
        vec![
            inst,
            comp,
            fill_main(label, row, 1.0),
            make_rect("dot", 0.0, 0.0, 10.0, 20.0),
            make_rect("badge", 0.0, 0.0, 40.0, 20.0),
        ],
    );
    let map = layout_expanded(&doc);
    assert_box(&map, "inst", (0.0, 0.0, 320.0, 20.0));
    assert_box(&map, "inst/badge", (280.0, 0.0, 40.0, 20.0));

    let badge = doc.nodes.get_mut(&NodeId::new("badge")).expect("badge");
    badge.width = 100.0;
    let map = layout_expanded(&doc);
    assert_box(&map, "inst/badge", (220.0, 0.0, 100.0, 20.0));
    assert_eq!(map[&occ("inst/label")].width, 220.0);
}

#[test]
fn growing_siblings_add_their_own_border_to_an_equal_share() {
    let row = LayoutMode::Horizontal;
    for (pad_a, pad_b) in [(16.0, 16.0), (16.0, 4.0)] {
        let grower = |id: &str, pad: f32, border: f32| {
            let al = AutoLayout {
                strokes_included_in_layout: true,
                ..horizontal(Justify::Center, padding(0.0, pad, 0.0, pad))
            };
            let mut frame = fill_main(auto_frame(id, 100.0, 48.0, al, vec![]), row, 1.0);
            if border > 0.0 {
                frame.strokes = vec![visible_stroke(border, StrokeAlign::Inside)];
            }
            frame
        };
        let al = AutoLayout {
            gap: 8.0,
            ..stack(row)
        };
        let map = layout_plain(vec![
            auto_frame("root", 342.0, 48.0, al, vec!["a", "b"]),
            grower("a", pad_a, 0.0),
            grower("b", pad_b, 1.0),
        ]);
        assert_box(&map, "a", (0.0, 0.0, 166.0, 48.0));
        assert_box(&map, "b", (174.0, 0.0, 168.0, 48.0));
    }
}
