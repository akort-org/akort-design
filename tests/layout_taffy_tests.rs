use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult, ErrorCode};
use akort_design::ir::{
    AkDesignDocument, Align, AutoLayout, BlendMode, ColorRgba, ConstraintAxis, Constraints, Effect,
    EffectKind, ExpandedInstance, FontFaceData, GridPlacement, GridTrack, Justify, LayoutMode,
    LineHeight, NodeId, NodeKind, NodeRecord, OccurrenceId, Padding, PageMeta, Paint, PaintKind,
    ResolvedView, ShapedText, SizingMode, Stroke, StrokeAlign, StrokeWeights, TextAutoResize,
    TextData, TextMetrics, TextStyle, Transform2D, ViewportSpec,
};
use akort_design::layout::{TaffyLayoutEngine, apply_constraints};
use akort_design::traits::{LayoutEngine, TextShaper};

struct MockTextShaper;

impl TextShaper for MockTextShaper {
    fn measure_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        let font_size = text.default_style.font_size.max(1.0);
        let char_w = font_size * 0.6;
        let line_h = match text.default_style.line_height {
            LineHeight::Pixels(px) => px.max(1.0),
            LineHeight::Percent(pct) => (font_size * (pct / 100.0)).max(1.0),
            LineHeight::Auto => font_size * 1.2,
        };

        let mut max_line_w = 0.0_f32;
        let mut total_lines = 0_usize;

        for paragraph in text.content.split('\n') {
            if let Some(limit) = max_width {
                let mut current_w = 0.0_f32;
                let mut has_word = false;
                for word in paragraph.split_whitespace() {
                    has_word = true;
                    let word_w = word.chars().count() as f32 * char_w;
                    if current_w == 0.0 {
                        current_w = word_w;
                    } else if current_w + char_w + word_w <= limit + 1e-4 {
                        current_w += char_w + word_w;
                    } else {
                        max_line_w = max_line_w.max(current_w);
                        total_lines += 1;
                        current_w = word_w;
                    }
                }
                if has_word {
                    max_line_w = max_line_w.max(current_w);
                }
                total_lines += 1;
            } else {
                let para_w = paragraph.chars().count() as f32 * char_w;
                max_line_w = max_line_w.max(para_w);
                total_lines += 1;
            }
        }

        let line_count = total_lines.max(1);
        let mut height = line_count as f32 * line_h;
        if text.auto_resize == TextAutoResize::Truncate
            && let Some(mh) = max_height
        {
            height = height.min(mh.max(0.0));
        }

        Ok(TextMetrics {
            width: max_line_w,
            height,
            baseline: font_size * 0.8,
            line_count,
        })
    }

    fn shape_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        let metrics = self.measure_text(text, max_width, max_height)?;
        Ok(ShapedText {
            metrics,
            runs: Vec::new(),
            truncated: false,
        })
    }

    fn font_face(&self, _face_id: &str) -> Option<FontFaceData> {
        None
    }

    fn available_fonts(&self) -> Vec<String> {
        vec!["Inter".to_owned()]
    }
}

struct FailingTextShaper;

impl TextShaper for FailingTextShaper {
    fn measure_text(
        &self,
        _text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        Err(DesignError::Layout("mock text shaper failure".to_owned()))
    }

    fn shape_text(
        &self,
        _text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        Err(DesignError::Layout("mock text shaper failure".to_owned()))
    }

    fn font_face(&self, _face_id: &str) -> Option<FontFaceData> {
        None
    }

    fn available_fonts(&self) -> Vec<String> {
        Vec::new()
    }
}

fn assert_approx(actual: f32, expected: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= 1e-3,
        "{label}: expected {expected}, got {actual}"
    );
}

fn make_doc(root_children: Vec<&str>, nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let mut node_map = BTreeMap::new();
    for node in nodes {
        node_map.insert(node.id.clone(), node);
    }
    AkDesignDocument {
        name: "test-doc".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Page 1".to_owned(),
            background: None,
            root_children: root_children.into_iter().map(NodeId::new).collect(),
        }],
        nodes: node_map,
        ..Default::default()
    }
}

fn make_frame(id: &str, x: f32, y: f32, w: f32, h: f32, children: Vec<&str>) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Frame,
        transform: Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        },
        width: w,
        height: h,
        children: children.into_iter().map(NodeId::new).collect(),
        ..Default::default()
    }
}

fn make_rect(id: &str, x: f32, y: f32, w: f32, h: f32) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Rectangle,
        transform: Transform2D {
            m02: x,
            m12: y,
            ..Transform2D::identity()
        },
        width: w,
        height: h,
        ..Default::default()
    }
}

fn visible_stroke(weight: f32, align: StrokeAlign) -> Stroke {
    Stroke {
        paint: Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                token_ref: None,
            },
        },
        weight,
        align,
        ..Default::default()
    }
}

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
    });

    let mut g_span = make_rect("g-span", 0.0, 0.0, 0.0, 0.0);
    g_span.layout_sizing_h = SizingMode::Fill;
    g_span.layout_sizing_v = SizingMode::Fill;
    g_span.grid_placement = Some(GridPlacement {
        row: Some(1),
        col: Some(1),
        row_span: 1,
        col_span: 2,
    });

    let mut g_col3 = make_rect("g-col3", 0.0, 0.0, 0.0, 0.0);
    g_col3.layout_sizing_h = SizingMode::Fill;
    g_col3.layout_sizing_v = SizingMode::Fill;
    g_col3.grid_placement = Some(GridPlacement {
        row: Some(1),
        col: Some(3),
        row_span: 2,
        col_span: 1,
    });

    let mut g_row2 = make_rect("g-row2", 0.0, 0.0, 60.0, 50.0);
    g_row2.grid_placement = Some(GridPlacement {
        row: Some(2),
        col: Some(1),
        row_span: 1,
        col_span: 1,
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
fn expanded_instances_layout_via_resolved_view() {
    let mut root = make_frame("root", 0.0, 0.0, 0.0, 0.0, vec!["inst-a"]);
    root.layout_sizing_h = SizingMode::Hug;
    root.layout_sizing_v = SizingMode::Hug;
    root.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(8.0),
        gap: 12.0,
        ..Default::default()
    });
    let mut inst_placeholder = make_frame("inst-a", 0.0, 0.0, 0.0, 0.0, vec![]);
    inst_placeholder.kind = NodeKind::Instance;

    let mut eff_btn = make_frame("btn-comp", 0.0, 0.0, 0.0, 0.0, vec![]);
    eff_btn.layout_sizing_h = SizingMode::Hug;
    eff_btn.layout_sizing_v = SizingMode::Hug;
    eff_btn.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(10.0),
        gap: 6.0,
        ..Default::default()
    });
    let eff_icon = make_rect("btn-icon", 0.0, 0.0, 16.0, 16.0);
    let eff_label = make_rect("btn-label", 0.0, 0.0, 64.0, 20.0);

    let occ_inst = OccurrenceId::new("inst-a");
    let occ_icon = occ_inst.child("icon");
    let occ_label = occ_inst.child("label");

    let mut resolved = ResolvedView::default();
    resolved.instances.insert(
        occ_inst.clone(),
        ExpandedInstance {
            occurrence_id: occ_inst.clone(),
            source_node_id: NodeId::new("inst-a"),
            component_id: Some(NodeId::new("btn-comp")),
            parent: Some(OccurrenceId::new("root")),
            children: vec![occ_icon.clone(), occ_label.clone()],
            effective_node: eff_btn,
        },
    );
    resolved.instances.insert(
        occ_icon.clone(),
        ExpandedInstance {
            occurrence_id: occ_icon.clone(),
            source_node_id: NodeId::new("btn-icon"),
            component_id: None,
            parent: Some(occ_inst.clone()),
            children: Vec::new(),
            effective_node: eff_icon,
        },
    );
    resolved.instances.insert(
        occ_label.clone(),
        ExpandedInstance {
            occurrence_id: occ_label.clone(),
            source_node_id: NodeId::new("btn-label"),
            component_id: None,
            parent: Some(occ_inst.clone()),
            children: Vec::new(),
            effective_node: eff_label,
        },
    );

    let doc = make_doc(vec!["root"], vec![root, inst_placeholder]);
    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("instance layout succeeds");

    assert_approx(map[&occ_icon].x, 18.0, "icon.x");
    assert_approx(map[&occ_icon].y, 18.0, "icon.y");
    assert_approx(map[&occ_label].x, 40.0, "label.x");
    assert_approx(map[&occ_label].y, 18.0, "label.y");
    assert_approx(map[&occ_inst].width, 106.0, "inst.w");
    assert_approx(map[&occ_inst].height, 40.0, "inst.h");
    assert_approx(map[&OccurrenceId::new("root")].width, 122.0, "root.w");
    assert_approx(map[&OccurrenceId::new("root")].height, 56.0, "root.h");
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

#[test]
fn render_bounds_strokes_effects_rotation_and_clipping() {
    let mut outside = make_rect("outside", 20.0, 30.0, 100.0, 50.0);
    outside.strokes = vec![visible_stroke(4.0, StrokeAlign::Outside)];

    let mut center = make_rect("center", 20.0, 30.0, 100.0, 50.0);
    center.strokes = vec![visible_stroke(4.0, StrokeAlign::Center)];

    let mut inside = make_rect("inside", 20.0, 30.0, 100.0, 50.0);
    inside.strokes = vec![visible_stroke(4.0, StrokeAlign::Inside)];

    let mut shadow = make_rect("shadow", 20.0, 30.0, 100.0, 50.0);
    shadow.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.25),
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 8.0,
            spread: 2.0,
            show_shadow_behind_node: false,
        },
    }];

    let mut blur = make_rect("blur", 20.0, 30.0, 100.0, 50.0);
    blur.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 6.0 },
    }];

    let mut rotated = make_rect("rotated", 20.0, 30.0, 100.0, 50.0);
    rotated.rotation = 90.0;

    let mut unclipped = make_frame("unclipped", 0.0, 0.0, 100.0, 100.0, vec!["overflow-1"]);
    unclipped.clips_content = false;
    let overflow_1 = make_rect("overflow-1", 60.0, 60.0, 80.0, 80.0);

    let mut clipped = make_frame("clipped", 0.0, 0.0, 100.0, 100.0, vec!["overflow-2"]);
    clipped.clips_content = true;
    let overflow_2 = make_rect("overflow-2", 60.0, 60.0, 80.0, 80.0);

    let doc = make_doc(
        vec![
            "outside",
            "center",
            "inside",
            "shadow",
            "blur",
            "rotated",
            "unclipped",
            "clipped",
        ],
        vec![
            outside, center, inside, shadow, blur, rotated, unclipped, overflow_1, clipped,
            overflow_2,
        ],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("render bounds layout succeeds");

    let b_out = map[&OccurrenceId::new("outside")];
    assert_approx(b_out.render_x, 16.0, "outside.rx");
    assert_approx(b_out.render_y, 26.0, "outside.ry");
    assert_approx(b_out.render_width, 108.0, "outside.rw");
    assert_approx(b_out.render_height, 58.0, "outside.rh");

    let b_ctr = map[&OccurrenceId::new("center")];
    assert_approx(b_ctr.render_x, 18.0, "center.rx");
    assert_approx(b_ctr.render_y, 28.0, "center.ry");
    assert_approx(b_ctr.render_width, 104.0, "center.rw");
    assert_approx(b_ctr.render_height, 54.0, "center.rh");

    let b_in = map[&OccurrenceId::new("inside")];
    assert_approx(b_in.render_x, 20.0, "inside.rx");
    assert_approx(b_in.render_width, 100.0, "inside.rw");

    let b_sh = map[&OccurrenceId::new("shadow")];
    assert_approx(b_sh.render_x, 10.0, "shadow.rx");
    assert_approx(b_sh.render_y, 24.0, "shadow.ry");
    assert_approx(b_sh.render_width, 120.0, "shadow.rw");
    assert_approx(b_sh.render_height, 70.0, "shadow.rh");

    let b_bl = map[&OccurrenceId::new("blur")];
    assert_approx(b_bl.render_x, 14.0, "blur.rx");
    assert_approx(b_bl.render_y, 24.0, "blur.ry");
    assert_approx(b_bl.render_width, 112.0, "blur.rw");
    assert_approx(b_bl.render_height, 62.0, "blur.rh");

    let b_rot = map[&OccurrenceId::new("rotated")];
    assert_approx(b_rot.render_x, 45.0, "rotated.rx");
    assert_approx(b_rot.render_y, 5.0, "rotated.ry");
    assert_approx(b_rot.render_width, 50.0, "rotated.rw");
    assert_approx(b_rot.render_height, 100.0, "rotated.rh");

    let b_unclip = map[&OccurrenceId::new("unclipped")];
    assert_approx(b_unclip.render_width, 140.0, "unclipped.rw unions child");
    assert_approx(b_unclip.render_height, 140.0, "unclipped.rh unions child");

    let b_clip = map[&OccurrenceId::new("clipped")];
    assert_approx(b_clip.render_width, 100.0, "clipped.rw clips child");
    assert_approx(b_clip.render_height, 100.0, "clipped.rh clips child");
}

#[test]
fn invisible_nodes_missing_page_and_cycle_guards() {
    let mut row = make_frame("row", 0.0, 0.0, 200.0, 50.0, vec!["v1", "hidden", "v2"]);
    row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 10.0,
        ..Default::default()
    });
    let v1 = make_rect("v1", 0.0, 0.0, 50.0, 20.0);
    let mut hidden = make_rect("hidden", 0.0, 0.0, 50.0, 20.0);
    hidden.visible = false;
    let v2 = make_rect("v2", 0.0, 0.0, 50.0, 20.0);

    let doc = make_doc(vec!["row"], vec![row, v1, hidden, v2]);
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("layout succeeds");

    assert!(!map.contains_key(&OccurrenceId::new("hidden")));
    assert_approx(
        map[&OccurrenceId::new("v2")].x,
        60.0,
        "v2.x skips hidden gap",
    );

    let not_found = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("no-such-page"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect_err("missing page must error");
    assert_eq!(not_found.code(), ErrorCode::NotFound);

    let mut cyc_a = make_frame("cyc-a", 0.0, 0.0, 100.0, 100.0, vec!["cyc-b"]);
    cyc_a.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        ..Default::default()
    });
    let mut cyc_b = make_frame("cyc-b", 0.0, 0.0, 50.0, 50.0, vec!["cyc-a"]);
    cyc_b.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        ..Default::default()
    });
    let cyc_doc = make_doc(vec!["cyc-a"], vec![cyc_a, cyc_b]);
    let cyc_err = TaffyLayoutEngine
        .compute_layout(
            &cyc_doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect_err("cycle must error");
    assert_eq!(cyc_err.code(), ErrorCode::LayoutError);
}
