use akort_design::error::ErrorCode;
use akort_design::ir::{
    Align, AutoLayout, ConstraintAxis, Constraints, LayoutMode, LineHeight, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Padding, ResolvedView, SizingMode, StrokeAlign, StrokeWeights,
    TextAutoResize, TextData, TextStyle, ViewportSpec,
};
use akort_design::layout::{TaffyLayoutEngine, apply_constraints};
use akort_design::traits::LayoutEngine;

use crate::common::{
    FailingTextShaper, MockTextShaper, assert_approx, make_doc, make_frame, make_rect,
    visible_stroke,
};

#[test]
fn sizing_modes_hug_fill_fixed_grow_and_align_self() {
    let mut root = make_frame("root", 0.0, 0.0, 300.0, 120.0, vec!["c1", "c2", "c3"]);
    root.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        align_items: Align::Start,
        ..Default::default()
    });
    let c1 = make_rect("c1", 0.0, 0.0, 60.0, 30.0);

    let mut c2 = make_rect("c2", 0.0, 0.0, 10.0, 30.0);
    c2.layout_sizing_h = SizingMode::Fill;
    c2.layout_grow = 1.0;
    c2.align_self = Some(Align::Center);

    let mut c3 = make_rect("c3", 0.0, 0.0, 10.0, 10.0);
    c3.layout_sizing_h = SizingMode::Fill;
    c3.layout_sizing_v = SizingMode::Fill;
    c3.layout_grow = 2.0;

    let mut hug = make_frame("hug", 0.0, 200.0, 0.0, 0.0, vec!["h1", "h2"]);
    hug.layout_sizing_h = SizingMode::Hug;
    hug.layout_sizing_v = SizingMode::Hug;
    hug.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 12.0,
        padding: Padding::uniform(10.0),
        ..Default::default()
    });
    let h1 = make_rect("h1", 0.0, 0.0, 40.0, 20.0);
    let h2 = make_rect("h2", 0.0, 0.0, 60.0, 35.0);

    let doc = make_doc(vec!["root", "hug"], vec![root, c1, c2, c3, hug, h1, h2]);
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("layout succeeds");

    let c2_box = map[&OccurrenceId::new("c2")];
    let c3_box = map[&OccurrenceId::new("c3")];
    assert_approx(c2_box.x, 60.0, "c2.x");
    assert_approx(c2_box.width, 80.0, "c2.w");
    assert_approx(c2_box.y, 45.0, "c2.y align_self center");
    assert_approx(c2_box.height, 30.0, "c2.h");

    assert_approx(c3_box.x, 140.0, "c3.x");
    assert_approx(c3_box.width, 160.0, "c3.w");
    assert_approx(c3_box.y, 0.0, "c3.y");
    assert_approx(c3_box.height, 120.0, "c3.h fill");

    let hug_box = map[&OccurrenceId::new("hug")];
    assert_approx(hug_box.width, 132.0, "hug.w");
    assert_approx(hug_box.height, 55.0, "hug.h");
}

#[test]
fn min_and_max_size_clamps() {
    let mut root = make_frame("root", 0.0, 0.0, 300.0, 200.0, vec!["c1", "c2"]);
    root.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        ..Default::default()
    });

    let mut c1 = make_rect("c1", 0.0, 0.0, 50.0, 50.0);
    c1.layout_sizing_h = SizingMode::Fill;
    c1.min_width = Some(200.0);
    c1.min_height = Some(80.0);

    let mut c2 = make_rect("c2", 0.0, 0.0, 50.0, 150.0);
    c2.layout_sizing_h = SizingMode::Fill;
    c2.max_width = Some(60.0);
    c2.max_height = Some(100.0);

    let doc = make_doc(vec!["root"], vec![root, c1, c2]);
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("layout succeeds");

    let c1_box = map[&OccurrenceId::new("c1")];
    let c2_box = map[&OccurrenceId::new("c2")];
    assert_approx(c1_box.width, 240.0, "c1.w");
    assert_approx(c1_box.height, 80.0, "c1.h clamped to min");
    assert_approx(c2_box.width, 60.0, "c2.w clamped to max");
    assert_approx(c2_box.height, 100.0, "c2.h clamped to max");
}

#[test]
fn strokes_included_in_layout_borders_take_space() {
    let mut per_side = make_frame("per-side", 0.0, 0.0, 200.0, 100.0, vec!["ps-child"]);
    per_side.strokes = vec![visible_stroke(1.0, StrokeAlign::Inside)];
    per_side.stroke_weights = Some(StrokeWeights {
        top: 4.0,
        right: 6.0,
        bottom: 8.0,
        left: 2.0,
    });
    per_side.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(10.0),
        strokes_included_in_layout: true,
        ..Default::default()
    });
    let mut ps_child = make_rect("ps-child", 0.0, 0.0, 0.0, 0.0);
    ps_child.layout_sizing_h = SizingMode::Fill;
    ps_child.layout_sizing_v = SizingMode::Fill;

    let mut uniform = make_frame("uniform", 0.0, 200.0, 200.0, 100.0, vec!["u-child"]);
    uniform.strokes = vec![visible_stroke(5.0, StrokeAlign::Inside)];
    uniform.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(10.0),
        strokes_included_in_layout: true,
        ..Default::default()
    });
    let mut u_child = make_rect("u-child", 0.0, 0.0, 0.0, 0.0);
    u_child.layout_sizing_h = SizingMode::Fill;
    u_child.layout_sizing_v = SizingMode::Fill;

    let mut excluded = make_frame("excluded", 0.0, 400.0, 200.0, 100.0, vec!["e-child"]);
    excluded.strokes = vec![visible_stroke(5.0, StrokeAlign::Inside)];
    excluded.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(10.0),
        strokes_included_in_layout: false,
        ..Default::default()
    });
    let mut e_child = make_rect("e-child", 0.0, 0.0, 0.0, 0.0);
    e_child.layout_sizing_h = SizingMode::Fill;
    e_child.layout_sizing_v = SizingMode::Fill;

    let doc = make_doc(
        vec!["per-side", "uniform", "excluded"],
        vec![per_side, ps_child, uniform, u_child, excluded, e_child],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("layout succeeds");

    let ps = map[&OccurrenceId::new("ps-child")];
    assert_approx(ps.x, 12.0, "ps.x");
    assert_approx(ps.y, 14.0, "ps.y");
    assert_approx(ps.width, 172.0, "ps.w");
    assert_approx(ps.height, 68.0, "ps.h");

    let u = map[&OccurrenceId::new("u-child")];
    assert_approx(u.x, 15.0, "u.x");
    assert_approx(u.y, 215.0, "u.y");
    assert_approx(u.width, 170.0, "u.w");
    assert_approx(u.height, 70.0, "u.h");

    let e = map[&OccurrenceId::new("e-child")];
    assert_approx(e.x, 10.0, "e.x");
    assert_approx(e.y, 410.0, "e.y");
    assert_approx(e.width, 180.0, "e.w");
    assert_approx(e.height, 80.0, "e.h");
}

#[test]
fn absolute_positioning_inside_auto_layout_and_resize_constraints() {
    let mut root = make_frame("root", 0.0, 0.0, 200.0, 100.0, vec!["c1", "badge", "c2"]);
    root.is_artboard = true;
    root.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(10.0),
        gap: 10.0,
        ..Default::default()
    });
    let c1 = make_rect("c1", 0.0, 0.0, 50.0, 30.0);
    let mut badge = make_rect("badge", 150.0, 60.0, 20.0, 20.0);
    badge.layout_positioning_absolute = true;
    badge.constraints = Constraints {
        horizontal: ConstraintAxis::Max,
        vertical: ConstraintAxis::Max,
    };
    let c2 = make_rect("c2", 0.0, 0.0, 50.0, 30.0);

    let doc = make_doc(vec!["root"], vec![root, c1, badge, c2]);

    let base_map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("base layout succeeds");
    assert_approx(base_map[&OccurrenceId::new("c1")].x, 10.0, "c1.x");
    assert_approx(base_map[&OccurrenceId::new("c2")].x, 70.0, "c2.x skips abs");
    assert_approx(base_map[&OccurrenceId::new("badge")].x, 150.0, "badge.x");
    assert_approx(base_map[&OccurrenceId::new("badge")].y, 60.0, "badge.y");

    let resized_view = ResolvedView {
        viewport: Some(ViewportSpec {
            name: None,
            width: 300,
            height: 150,
            scale: 1.0,
        }),
        ..Default::default()
    };
    let resized_map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resized_view, &MockTextShaper)
        .expect("resized layout succeeds");
    assert_approx(
        resized_map[&OccurrenceId::new("badge")].x,
        250.0,
        "badge.x max",
    );
    assert_approx(
        resized_map[&OccurrenceId::new("badge")].y,
        110.0,
        "badge.y max",
    );
}

#[test]
fn all_five_constraint_axes_under_parent_resize() {
    let safe = apply_constraints(
        10.0,
        15.0,
        20.0,
        25.0,
        0.0,
        -5.0,
        200.0,
        300.0,
        Constraints {
            horizontal: ConstraintAxis::Scale,
            vertical: ConstraintAxis::Scale,
        },
    );
    assert!(safe.0.is_finite() && safe.1.is_finite() && safe.2.is_finite() && safe.3.is_finite());
    assert_approx(safe.0, 10.0, "safe.x");
    assert_approx(safe.2, 20.0, "safe.w");

    let mut board = make_frame(
        "board",
        0.0,
        0.0,
        200.0,
        100.0,
        vec!["min", "center", "max", "stretch", "scale"],
    );
    board.is_artboard = true;

    let mut n_min = make_rect("min", 10.0, 10.0, 40.0, 20.0);
    n_min.constraints = Constraints {
        horizontal: ConstraintAxis::Min,
        vertical: ConstraintAxis::Min,
    };

    let mut n_center = make_rect("center", 80.0, 40.0, 40.0, 20.0);
    n_center.constraints = Constraints {
        horizontal: ConstraintAxis::Center,
        vertical: ConstraintAxis::Center,
    };

    let mut n_max = make_rect("max", 150.0, 70.0, 40.0, 20.0);
    n_max.constraints = Constraints {
        horizontal: ConstraintAxis::Max,
        vertical: ConstraintAxis::Max,
    };

    let mut n_stretch = make_rect("stretch", 20.0, 10.0, 160.0, 80.0);
    n_stretch.constraints = Constraints {
        horizontal: ConstraintAxis::Stretch,
        vertical: ConstraintAxis::Stretch,
    };

    let mut n_scale = make_rect("scale", 20.0, 10.0, 50.0, 20.0);
    n_scale.constraints = Constraints {
        horizontal: ConstraintAxis::Scale,
        vertical: ConstraintAxis::Scale,
    };

    let doc = make_doc(
        vec!["board"],
        vec![board, n_min, n_center, n_max, n_stretch, n_scale],
    );
    let view = ResolvedView {
        viewport: Some(ViewportSpec {
            name: None,
            width: 400,
            height: 200,
            scale: 1.0,
        }),
        ..Default::default()
    };
    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &view, &MockTextShaper)
        .expect("constraints layout succeeds");

    let b_min = map[&OccurrenceId::new("min")];
    assert_approx(b_min.x, 10.0, "min.x");
    assert_approx(b_min.y, 10.0, "min.y");
    assert_approx(b_min.width, 40.0, "min.w");
    assert_approx(b_min.height, 20.0, "min.h");

    let b_center = map[&OccurrenceId::new("center")];
    assert_approx(b_center.x, 180.0, "center.x");
    assert_approx(b_center.y, 90.0, "center.y");
    assert_approx(b_center.width, 40.0, "center.w");
    assert_approx(b_center.height, 20.0, "center.h");

    let b_max = map[&OccurrenceId::new("max")];
    assert_approx(b_max.x, 350.0, "max.x");
    assert_approx(b_max.y, 170.0, "max.y");
    assert_approx(b_max.width, 40.0, "max.w");
    assert_approx(b_max.height, 20.0, "max.h");

    let b_stretch = map[&OccurrenceId::new("stretch")];
    assert_approx(b_stretch.x, 20.0, "stretch.x");
    assert_approx(b_stretch.y, 10.0, "stretch.y");
    assert_approx(b_stretch.width, 360.0, "stretch.w");
    assert_approx(b_stretch.height, 180.0, "stretch.h");

    let b_scale = map[&OccurrenceId::new("scale")];
    assert_approx(b_scale.x, 40.0, "scale.x");
    assert_approx(b_scale.y, 20.0, "scale.y");
    assert_approx(b_scale.width, 100.0, "scale.w");
    assert_approx(b_scale.height, 40.0, "scale.h");
}

#[test]
fn responsive_viewport_artboard_reflow() {
    let mut artboard = make_frame("artboard", 0.0, 0.0, 1440.0, 900.0, vec!["header"]);
    artboard.is_artboard = true;
    let mut header = make_frame("header", 16.0, 16.0, 1408.0, 60.0, vec!["h-fill"]);
    header.constraints = Constraints {
        horizontal: ConstraintAxis::Stretch,
        vertical: ConstraintAxis::Min,
    };
    header.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(8.0),
        ..Default::default()
    });
    let mut h_fill = make_rect("h-fill", 0.0, 0.0, 0.0, 44.0);
    h_fill.layout_sizing_h = SizingMode::Fill;

    let sibling = make_frame("helper-frame", 1600.0, 0.0, 200.0, 200.0, vec![]);

    let doc = make_doc(
        vec!["artboard", "helper-frame"],
        vec![artboard, header, h_fill, sibling],
    );
    let view = ResolvedView {
        viewport: Some(ViewportSpec {
            name: Some("mobile".to_owned()),
            width: 375,
            height: 812,
            scale: 1.0,
        }),
        ..Default::default()
    };
    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &view, &MockTextShaper)
        .expect("viewport layout succeeds");

    assert_approx(
        map[&OccurrenceId::new("artboard")].width,
        375.0,
        "artboard.w",
    );
    assert_approx(
        map[&OccurrenceId::new("artboard")].height,
        812.0,
        "artboard.h",
    );
    assert_approx(map[&OccurrenceId::new("header")].width, 343.0, "header.w");
    assert_approx(map[&OccurrenceId::new("h-fill")].width, 327.0, "h-fill.w");
    assert_approx(
        map[&OccurrenceId::new("helper-frame")].width,
        200.0,
        "non-artboard stays authored width",
    );

    let fallback_frame = make_frame("plain-frame", 0.0, 0.0, 1200.0, 800.0, vec![]);
    let fallback_doc = make_doc(vec!["plain-frame"], vec![fallback_frame]);
    let fb_map = TaffyLayoutEngine
        .compute_layout(
            &fallback_doc,
            &NodeId::new("page-1"),
            &view,
            &MockTextShaper,
        )
        .expect("fallback viewport layout succeeds");
    assert_approx(
        fb_map[&OccurrenceId::new("plain-frame")].width,
        375.0,
        "fallback.w",
    );
    assert_approx(
        fb_map[&OccurrenceId::new("plain-frame")].height,
        812.0,
        "fallback.h",
    );
}

#[test]
fn text_wrap_height_feedback_into_hug_parent_and_error_propagation() {
    let make_text = |id: &str, auto_resize: TextAutoResize, sizing_h: SizingMode| NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: sizing_h,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: "aaaa bbbb cccc dddd".to_owned(),
            default_style: TextStyle {
                font_size: 10.0,
                line_height: LineHeight::Auto,
                ..Default::default()
            },
            auto_resize,
            ..Default::default()
        }),
        ..Default::default()
    };

    let mut card_wide = make_frame("card-wide", 0.0, 0.0, 80.0, 0.0, vec!["txt-wide"]);
    card_wide.layout_sizing_v = SizingMode::Hug;
    card_wide.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        padding: Padding::uniform(10.0),
        ..Default::default()
    });
    let txt_wide = make_text("txt-wide", TextAutoResize::Height, SizingMode::Fill);

    let mut card_narrow = make_frame("card-narrow", 0.0, 200.0, 50.0, 0.0, vec!["txt-narrow"]);
    card_narrow.layout_sizing_v = SizingMode::Hug;
    card_narrow.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        padding: Padding::uniform(10.0),
        ..Default::default()
    });
    let txt_narrow = make_text("txt-narrow", TextAutoResize::Height, SizingMode::Fill);

    let mut card_auto = make_frame("card-auto", 0.0, 400.0, 0.0, 0.0, vec!["txt-auto"]);
    card_auto.layout_sizing_h = SizingMode::Hug;
    card_auto.layout_sizing_v = SizingMode::Hug;
    card_auto.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        ..Default::default()
    });
    let txt_auto = make_text("txt-auto", TextAutoResize::WidthAndHeight, SizingMode::Hug);

    let doc = make_doc(
        vec!["card-wide", "card-narrow", "card-auto"],
        vec![
            card_wide,
            txt_wide,
            card_narrow,
            txt_narrow,
            card_auto,
            txt_auto,
        ],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("text layout succeeds");

    assert_approx(
        map[&OccurrenceId::new("txt-wide")].width,
        60.0,
        "txt-wide.w",
    );
    assert_approx(
        map[&OccurrenceId::new("txt-wide")].height,
        24.0,
        "txt-wide.h 2 lines",
    );
    assert_approx(
        map[&OccurrenceId::new("card-wide")].height,
        44.0,
        "card-wide.h hug",
    );

    assert_approx(
        map[&OccurrenceId::new("txt-narrow")].width,
        30.0,
        "txt-narrow.w",
    );
    assert_approx(
        map[&OccurrenceId::new("txt-narrow")].height,
        48.0,
        "txt-narrow.h 4 lines",
    );
    assert_approx(
        map[&OccurrenceId::new("card-narrow")].height,
        68.0,
        "card-narrow.h hug",
    );

    assert_approx(
        map[&OccurrenceId::new("txt-auto")].width,
        114.0,
        "txt-auto.w unconstrained",
    );
    assert_approx(
        map[&OccurrenceId::new("txt-auto")].height,
        12.0,
        "txt-auto.h 1 line",
    );
    assert_approx(
        map[&OccurrenceId::new("card-auto")].width,
        114.0,
        "card-auto.w",
    );

    let err = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &FailingTextShaper,
        )
        .expect_err("shaper error must propagate");
    assert_eq!(err.code(), ErrorCode::LayoutError);
}
