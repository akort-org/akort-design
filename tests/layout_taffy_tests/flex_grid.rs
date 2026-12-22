use std::collections::BTreeMap;

use akort_design::ir::{
    Align, AutoLayout, GridPlacement, GridTrack, Justify, LayoutMode, LineHeight, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Padding, ResolvedView, SizingMode, TextAutoResize, TextData,
    TextStyle, VariableValue,
};
use akort_design::layout::TaffyLayoutEngine;
use akort_design::traits::LayoutEngine;

use crate::common::{MockTextShaper, assert_approx, make_doc, make_frame, make_rect};

#[test]
fn flex_horizontal_and_vertical_with_padding_and_gap() {
    let mut row = make_frame("row", 10.0, 20.0, 300.0, 100.0, vec!["r1", "r2"]);
    row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 10.0,
        padding: Padding {
            top: 8.0,
            right: 12.0,
            bottom: 8.0,
            left: 16.0,
        },
        ..Default::default()
    });
    let r1 = make_rect("r1", 0.0, 0.0, 50.0, 30.0);
    let r2 = make_rect("r2", 0.0, 0.0, 70.0, 40.0);

    let mut col = make_frame("col", 0.0, 200.0, 200.0, 0.0, vec!["v1", "v2"]);
    col.layout_sizing_v = SizingMode::Hug;
    col.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        gap: 8.0,
        padding: Padding::uniform(12.0),
        ..Default::default()
    });
    let v1 = make_rect("v1", 0.0, 0.0, 80.0, 20.0);
    let v2 = make_rect("v2", 0.0, 0.0, 100.0, 30.0);

    let doc = make_doc(vec!["row", "col"], vec![row, r1, r2, col, v1, v2]);
    let engine = TaffyLayoutEngine;
    let map = engine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("layout succeeds");

    let r1_box = map[&OccurrenceId::new("r1")];
    let r2_box = map[&OccurrenceId::new("r2")];
    assert_approx(r1_box.x, 26.0, "r1.x");
    assert_approx(r1_box.y, 28.0, "r1.y");
    assert_approx(r1_box.width, 50.0, "r1.w");
    assert_approx(r2_box.x, 86.0, "r2.x");
    assert_approx(r2_box.y, 28.0, "r2.y");
    assert_approx(r2_box.height, 40.0, "r2.h");

    let col_box = map[&OccurrenceId::new("col")];
    let v1_box = map[&OccurrenceId::new("v1")];
    let v2_box = map[&OccurrenceId::new("v2")];
    assert_approx(col_box.width, 200.0, "col.w");
    assert_approx(col_box.height, 82.0, "col.h");
    assert_approx(v1_box.x, 12.0, "v1.x");
    assert_approx(v1_box.y, 212.0, "v1.y");
    assert_approx(v2_box.x, 12.0, "v2.x");
    assert_approx(v2_box.y, 240.0, "v2.y");
}

#[test]
fn flex_wrap_counter_axis_spacing_none_nan_and_explicit() {
    let cases = [
        (None, 40.0, 70.0),
        (Some(f32::NAN), 40.0, 70.0),
        (Some(25.0), 55.0, 85.0),
    ];

    for (counter_spacing, expected_c3_y, expected_h) in cases {
        let mut wrap_box = make_frame("wrap", 0.0, 0.0, 200.0, 0.0, vec!["c1", "c2", "c3"]);
        wrap_box.layout_sizing_v = SizingMode::Hug;
        wrap_box.auto_layout = Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            wrap: true,
            gap: 10.0,
            counter_axis_spacing: counter_spacing,
            ..Default::default()
        });
        let c1 = make_rect("c1", 0.0, 0.0, 90.0, 30.0);
        let c2 = make_rect("c2", 0.0, 0.0, 90.0, 30.0);
        let c3 = make_rect("c3", 0.0, 0.0, 90.0, 30.0);

        let doc = make_doc(vec!["wrap"], vec![wrap_box, c1, c2, c3]);
        let map = TaffyLayoutEngine
            .compute_layout(
                &doc,
                &NodeId::new("page-1"),
                &ResolvedView::default(),
                &MockTextShaper,
            )
            .expect("wrap layout succeeds");

        let c1_box = map[&OccurrenceId::new("c1")];
        let c2_box = map[&OccurrenceId::new("c2")];
        let c3_box = map[&OccurrenceId::new("c3")];
        let parent_box = map[&OccurrenceId::new("wrap")];

        assert_approx(c1_box.x, 0.0, "c1.x");
        assert_approx(c2_box.x, 100.0, "c2.x");
        assert_approx(c3_box.x, 0.0, "c3.x");
        assert_approx(c3_box.y, expected_c3_y, "c3.y");
        assert_approx(parent_box.height, expected_h, "wrap.h");
    }
}

#[test]
fn justify_and_align_modes() {
    let mut sb = make_frame("sb", 0.0, 0.0, 300.0, 100.0, vec!["a", "b"]);
    sb.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        justify: Justify::SpaceBetween,
        align_items: Align::Center,
        ..Default::default()
    });
    let a = make_rect("a", 0.0, 0.0, 50.0, 20.0);
    let b = make_rect("b", 0.0, 0.0, 50.0, 40.0);

    let mut center_stretch = make_frame("cs", 0.0, 200.0, 300.0, 100.0, vec!["c", "d"]);
    center_stretch.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        justify: Justify::Center,
        align_items: Align::Stretch,
        ..Default::default()
    });
    let mut c = make_rect("c", 0.0, 0.0, 50.0, 20.0);
    c.layout_sizing_v = SizingMode::Hug;
    let d = make_rect("d", 0.0, 0.0, 50.0, 40.0);

    let mut end_row = make_frame("end", 0.0, 400.0, 300.0, 100.0, vec!["e", "f"]);
    end_row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        justify: Justify::End,
        align_items: Align::End,
        ..Default::default()
    });
    let e = make_rect("e", 0.0, 0.0, 50.0, 20.0);
    let f = make_rect("f", 0.0, 0.0, 50.0, 40.0);

    let doc = make_doc(
        vec!["sb", "cs", "end"],
        vec![sb, a, b, center_stretch, c, d, end_row, e, f],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("layout succeeds");

    assert_approx(map[&OccurrenceId::new("a")].x, 0.0, "a.x");
    assert_approx(map[&OccurrenceId::new("a")].y, 40.0, "a.y");
    assert_approx(map[&OccurrenceId::new("b")].x, 250.0, "b.x");
    assert_approx(map[&OccurrenceId::new("b")].y, 30.0, "b.y");

    assert_approx(map[&OccurrenceId::new("c")].x, 100.0, "c.x");
    assert_approx(map[&OccurrenceId::new("c")].height, 100.0, "c.h stretched");
    assert_approx(map[&OccurrenceId::new("d")].x, 150.0, "d.x");
    assert_approx(map[&OccurrenceId::new("d")].height, 40.0, "d.h fixed");

    assert_approx(map[&OccurrenceId::new("e")].x, 200.0, "e.x");
    assert_approx(map[&OccurrenceId::new("e")].y, 480.0, "e.y");
    assert_approx(map[&OccurrenceId::new("f")].x, 250.0, "f.x");
    assert_approx(map[&OccurrenceId::new("f")].y, 460.0, "f.y");
}

#[test]
fn css_grid_tracks_and_placement_spans() {
    let mut grid = make_frame(
        "grid",
        0.0,
        0.0,
        320.0,
        150.0,
        vec!["g-hug", "g-span", "g-col3", "g-row2"],
    );
    grid.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Grid,
        gap: 10.0,
        counter_axis_spacing: Some(10.0),
        grid_columns: vec![
            GridTrack::Fixed(60.0),
            GridTrack::Fr(1.0),
            GridTrack::Fr(2.0),
            GridTrack::Hug,
        ],
        grid_rows: vec![GridTrack::Fixed(40.0), GridTrack::Auto],
        ..Default::default()
    });

    let mut g_hug = make_rect("g-hug", 0.0, 0.0, 50.0, 40.0);
    g_hug.grid_placement = Some(GridPlacement {
        row: Some(1),
        col: Some(4),
        row_span: 1,
        col_span: 1,
        ..GridPlacement::default()
    });

    let mut g_span = make_rect("g-span", 0.0, 0.0, 0.0, 0.0);
    g_span.layout_sizing_h = SizingMode::Fill;
    g_span.layout_sizing_v = SizingMode::Fill;
    g_span.grid_placement = Some(GridPlacement {
        row: Some(1),
        col: Some(1),
        row_span: 1,
        col_span: 2,
        ..GridPlacement::default()
    });

    let mut g_col3 = make_rect("g-col3", 0.0, 0.0, 0.0, 0.0);
    g_col3.layout_sizing_h = SizingMode::Fill;
    g_col3.layout_sizing_v = SizingMode::Fill;
    g_col3.grid_placement = Some(GridPlacement {
        row: Some(1),
        col: Some(3),
        row_span: 2,
        col_span: 1,
        ..GridPlacement::default()
    });

    let mut g_row2 = make_rect("g-row2", 0.0, 0.0, 60.0, 50.0);
    g_row2.grid_placement = Some(GridPlacement {
        row: Some(2),
        col: Some(1),
        row_span: 1,
        col_span: 1,
        ..GridPlacement::default()
    });

    let doc = make_doc(vec!["grid"], vec![grid, g_hug, g_span, g_col3, g_row2]);
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("grid layout succeeds");

    let hug_b = map[&OccurrenceId::new("g-hug")];
    let span_b = map[&OccurrenceId::new("g-span")];
    let col3_b = map[&OccurrenceId::new("g-col3")];
    let row2_b = map[&OccurrenceId::new("g-row2")];

    assert_approx(hug_b.x, 270.0, "g-hug.x");
    assert_approx(hug_b.width, 50.0, "g-hug.w");

    assert_approx(span_b.x, 0.0, "g-span.x");
    assert_approx(span_b.y, 0.0, "g-span.y");
    assert_approx(span_b.width, 130.0, "g-span.w");
    assert_approx(span_b.height, 40.0, "g-span.h");

    assert_approx(col3_b.x, 140.0, "g-col3.x");
    assert_approx(col3_b.width, 120.0, "g-col3.w");
    assert_approx(col3_b.height, 100.0, "g-col3.h spans 2 rows");

    assert_approx(row2_b.x, 0.0, "g-row2.x");
    assert_approx(row2_b.y, 50.0, "g-row2.y");
    assert_approx(row2_b.height, 50.0, "g-row2.h");
}

#[test]
fn flex_baseline_aligns_text_children_on_shaped_baseline_not_bottom_edge() {
    let mut row = make_frame("row", 0.0, 0.0, 0.0, 0.0, vec!["large", "small"]);
    row.layout_sizing_h = SizingMode::Hug;
    row.layout_sizing_v = SizingMode::Hug;
    row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        align_items: Align::Baseline,
        ..Default::default()
    });

    let large = NodeRecord {
        id: NodeId::new("large"),
        name: "large".to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: SizingMode::Hug,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: "Big".to_owned(),
            default_style: TextStyle {
                font_size: 30.0,
                line_height: LineHeight::Auto,
                ..Default::default()
            },
            auto_resize: TextAutoResize::WidthAndHeight,
            ..Default::default()
        }),
        ..Default::default()
    };

    let small = NodeRecord {
        id: NodeId::new("small"),
        name: "small".to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: SizingMode::Hug,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: "tiny".to_owned(),
            default_style: TextStyle {
                font_size: 10.0,
                line_height: LineHeight::Auto,
                ..Default::default()
            },
            auto_resize: TextAutoResize::WidthAndHeight,
            ..Default::default()
        }),
        ..Default::default()
    };

    let doc = make_doc(vec!["row"], vec![row, large, small]);
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("baseline layout succeeds");

    let large_box = map[&OccurrenceId::new("large")];
    let small_box = map[&OccurrenceId::new("small")];
    assert_approx(large_box.height, 36.0, "large.h");
    assert_approx(small_box.height, 12.0, "small.h");
    assert_approx(large_box.y, 0.0, "large.y");
    assert_approx(small_box.y, 16.0, "small.y aligns baselines at 24.0");
}

#[test]
fn negative_auto_layout_gap_and_counter_axis_spacing_and_wrapped_space_between() {
    let mut neg_row = make_frame("neg-row", 0.0, 0.0, 0.0, 0.0, vec!["c0", "c1", "c2"]);
    neg_row.layout_sizing_h = SizingMode::Hug;
    neg_row.layout_sizing_v = SizingMode::Hug;
    neg_row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: -10.0,
        ..Default::default()
    });
    let c0 = make_rect("c0", 0.0, 0.0, 40.0, 20.0);
    let c1 = make_rect("c1", 0.0, 0.0, 40.0, 20.0);
    let c2 = make_rect("c2", 0.0, 0.0, 40.0, 20.0);

    let mut neg_wrap = make_frame(
        "neg-wrap",
        0.0,
        100.0,
        90.0,
        0.0,
        vec!["w0", "w1", "w2", "w3"],
    );
    neg_wrap.layout_sizing_h = SizingMode::Fixed;
    neg_wrap.layout_sizing_v = SizingMode::Hug;
    neg_wrap.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        wrap: true,
        gap: 0.0,
        counter_axis_spacing: Some(-6.0),
        ..Default::default()
    });
    let w0 = make_rect("w0", 0.0, 0.0, 40.0, 20.0);
    let w1 = make_rect("w1", 0.0, 0.0, 40.0, 20.0);
    let w2 = make_rect("w2", 0.0, 0.0, 40.0, 20.0);
    let w3 = make_rect("w3", 0.0, 0.0, 40.0, 20.0);

    let mut sb_explicit = make_frame(
        "sb-explicit",
        0.0,
        200.0,
        90.0,
        120.0,
        vec!["se0", "se1", "se2", "se3"],
    );
    sb_explicit.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        wrap: true,
        gap: 0.0,
        counter_axis_spacing: Some(0.0),
        align_content: Some(Align::SpaceBetween),
        ..Default::default()
    });
    let se0 = make_rect("se0", 0.0, 0.0, 40.0, 20.0);
    let se1 = make_rect("se1", 0.0, 0.0, 40.0, 20.0);
    let se2 = make_rect("se2", 0.0, 0.0, 40.0, 20.0);
    let se3 = make_rect("se3", 0.0, 0.0, 40.0, 20.0);

    let mut sb_fallback = make_frame(
        "sb-fallback",
        200.0,
        200.0,
        90.0,
        120.0,
        vec!["sf0", "sf1", "sf2", "sf3"],
    );
    sb_fallback.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        wrap: true,
        gap: 0.0,
        counter_axis_spacing: Some(0.0),
        align_items: Align::SpaceBetween,
        align_content: None,
        ..Default::default()
    });
    let sf0 = make_rect("sf0", 0.0, 0.0, 40.0, 20.0);
    let sf1 = make_rect("sf1", 0.0, 0.0, 40.0, 20.0);
    let sf2 = make_rect("sf2", 0.0, 0.0, 40.0, 20.0);
    let sf3 = make_rect("sf3", 0.0, 0.0, 40.0, 20.0);

    let mut bound_row = make_frame("bound-row", 0.0, 400.0, 0.0, 0.0, vec!["b0", "b1"]);
    bound_row.layout_sizing_h = SizingMode::Hug;
    bound_row.layout_sizing_v = SizingMode::Hug;
    bound_row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 0.0,
        ..Default::default()
    });
    let b0 = make_rect("b0", 0.0, 0.0, 40.0, 20.0);
    let b1 = make_rect("b1", 0.0, 0.0, 40.0, 20.0);

    let mut bound_wrap = make_frame(
        "bound-wrap",
        0.0,
        500.0,
        90.0,
        0.0,
        vec!["bw0", "bw1", "bw2", "bw3"],
    );
    bound_wrap.layout_sizing_h = SizingMode::Fixed;
    bound_wrap.layout_sizing_v = SizingMode::Hug;
    bound_wrap.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        wrap: true,
        gap: 0.0,
        counter_axis_spacing: Some(0.0),
        ..Default::default()
    });
    let bw0 = make_rect("bw0", 0.0, 0.0, 40.0, 20.0);
    let bw1 = make_rect("bw1", 0.0, 0.0, 40.0, 20.0);
    let bw2 = make_rect("bw2", 0.0, 0.0, 40.0, 20.0);
    let bw3 = make_rect("bw3", 0.0, 0.0, 40.0, 20.0);

    let doc = make_doc(
        vec![
            "neg-row",
            "neg-wrap",
            "sb-explicit",
            "sb-fallback",
            "bound-row",
            "bound-wrap",
        ],
        vec![
            neg_row,
            c0,
            c1,
            c2,
            neg_wrap,
            w0,
            w1,
            w2,
            w3,
            sb_explicit,
            se0,
            se1,
            se2,
            se3,
            sb_fallback,
            sf0,
            sf1,
            sf2,
            sf3,
            bound_row,
            b0,
            b1,
            bound_wrap,
            bw0,
            bw1,
            bw2,
            bw3,
        ],
    );

    let mut resolved = ResolvedView::default();
    resolved.bindings.node_values.insert(
        OccurrenceId::new("bound-row"),
        BTreeMap::from([("gap".to_owned(), VariableValue::Float(-8.0))]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("bound-wrap"),
        BTreeMap::from([(
            "counter_axis_spacing".to_owned(),
            VariableValue::Float(-6.0),
        )]),
    );

    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("negative gap and wrapped SpaceBetween layout succeeds");

    assert_approx(map[&OccurrenceId::new("c0")].x, 0.0, "c0.x");
    assert_approx(map[&OccurrenceId::new("c1")].x, 30.0, "c1.x");
    assert_approx(map[&OccurrenceId::new("c2")].x, 60.0, "c2.x");
    assert_approx(map[&OccurrenceId::new("neg-row")].width, 100.0, "neg-row.w");

    assert_approx(map[&OccurrenceId::new("w0")].y, 100.0, "w0.y");
    assert_approx(map[&OccurrenceId::new("w2")].y, 114.0, "w2.y");
    assert_approx(map[&OccurrenceId::new("w3")].y, 114.0, "w3.y");
    assert_approx(
        map[&OccurrenceId::new("neg-wrap")].height,
        34.0,
        "neg-wrap.h",
    );

    assert_approx(map[&OccurrenceId::new("se0")].y, 200.0, "se0.y");
    assert_approx(map[&OccurrenceId::new("se2")].y, 300.0, "se2.y");
    assert_approx(map[&OccurrenceId::new("se3")].y, 300.0, "se3.y");

    assert_approx(map[&OccurrenceId::new("sf0")].y, 200.0, "sf0.y");
    assert_approx(map[&OccurrenceId::new("sf2")].y, 300.0, "sf2.y");
    assert_approx(map[&OccurrenceId::new("sf3")].y, 300.0, "sf3.y");

    assert_approx(map[&OccurrenceId::new("b0")].x, 0.0, "b0.x");
    assert_approx(map[&OccurrenceId::new("b1")].x, 32.0, "b1.x");
    assert_approx(
        map[&OccurrenceId::new("bound-row")].width,
        72.0,
        "bound-row.w honors negative gap binding",
    );

    assert_approx(map[&OccurrenceId::new("bw0")].y, 500.0, "bw0.y");
    assert_approx(map[&OccurrenceId::new("bw2")].y, 514.0, "bw2.y");
    assert_approx(map[&OccurrenceId::new("bw3")].y, 514.0, "bw3.y");
    assert_approx(
        map[&OccurrenceId::new("bound-wrap")].height,
        34.0,
        "bound-wrap.h honors negative counter_axis_spacing binding",
    );
}
