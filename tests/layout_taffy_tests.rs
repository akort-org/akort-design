use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult, ErrorCode};
use akort_design::ir::{
    AkDesignDocument, Align, AutoLayout, BlendMode, ColorRgba, ConstraintAxis, Constraints, Effect,
    EffectKind, ExpandedInstance, FontFaceData, FontSpec, GradientStop, GridPlacement, GridTrack,
    Justify, LayoutBox, LayoutMode, LetterSpacing, LineHeight, NodeId, NodeKind, NodeRecord,
    OccurrenceId, Padding, PageMeta, Paint, PaintKind, ResolvedStyleSnapshot, ResolvedView,
    ShapedText, SizingMode, SourceId, Stroke, StrokeAlign, StrokeCap, StrokeWeights,
    TextAutoResize, TextCase, TextData, TextDecoration, TextMetrics, TextRun, TextStyle,
    Transform2D, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
    ViewportSpec,
};
use akort_design::layout::{
    TaffyLayoutEngine, apply_constraints, compute_world_transforms, materialize_node_bindings,
    resolve_occurrence, resolve_root_occurrence, transform_point_2d,
};
use akort_design::scene::expand_scene;
use akort_design::traits::{LayoutEngine, TextShaper};
use akort_design::variables::resolve_view_bindings;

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
            budget_guard: akort_design::limits::ReservationHandle::default(),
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

#[test]
fn layout_honors_resolved_variable_bindings() {
    let mut row = make_frame(
        "row",
        0.0,
        0.0,
        0.0,
        0.0,
        vec!["c1", "c2", "lbl", "lbl-styled", "inst-override"],
    );
    row.layout_sizing_h = SizingMode::Hug;
    row.layout_sizing_v = SizingMode::Hug;
    row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 0.0,
        padding: Padding::uniform(0.0),
        ..Default::default()
    });
    row.variable_bindings
        .fields
        .insert("gap".to_owned(), "space.md".to_owned());

    let c1 = make_rect("c1", 0.0, 0.0, 20.0, 30.0);
    let c2 = make_rect("c2", 0.0, 0.0, 10.0, 20.0);

    let lbl = NodeRecord {
        id: NodeId::new("lbl"),
        name: "lbl".to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: SizingMode::Hug,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: "hello".to_owned(),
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

    let lbl_styled = NodeRecord {
        id: NodeId::new("lbl-styled"),
        name: "lbl-styled".to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: SizingMode::Hug,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: "hello".to_owned(),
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

    let mut inst_placeholder = make_frame("inst-override", 0.0, 0.0, 20.0, 20.0, vec![]);
    inst_placeholder.kind = NodeKind::Instance;

    let eff_box = make_rect("comp-box", 0.0, 0.0, 20.0, 20.0);
    let occ_inst = OccurrenceId::new("row").child("inst-override");

    let mut resolved = ResolvedView::default();
    resolved.instances.insert(
        occ_inst.clone(),
        ExpandedInstance {
            occurrence_id: occ_inst.clone(),
            source_node_id: NodeId::new("inst-override"),
            component_id: Some(NodeId::new("comp-box")),
            parent: Some(OccurrenceId::new("row")),
            children: Vec::new(),
            effective_node: eff_box,
        },
    );

    resolved.bindings.node_values.insert(
        OccurrenceId::new("row"),
        BTreeMap::from([
            ("gap".to_owned(), VariableValue::Float(24.0)),
            ("padding".to_owned(), VariableValue::Float(10.0)),
            ("padding.left".to_owned(), VariableValue::Float(16.0)),
        ]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("c1"),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(80.0))]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("c2"),
        BTreeMap::from([("min_width".to_owned(), VariableValue::Float(50.0))]),
    );
    resolved.bindings.resolved_styles.insert(
        OccurrenceId::new("lbl"),
        BTreeMap::from([(
            "text".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "body".to_owned(),
                style_kind: "text".to_owned(),
                text_style: Some(TextStyle {
                    font_size: 15.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("lbl"),
        BTreeMap::from([("text.font_size".to_owned(), VariableValue::Float(20.0))]),
    );
    resolved.bindings.resolved_styles.insert(
        OccurrenceId::new("lbl-styled"),
        BTreeMap::from([(
            "text".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "body".to_owned(),
                style_kind: "text".to_owned(),
                text_style: Some(TextStyle {
                    font_size: 15.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("comp-box"),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(40.0))]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("inst-override"),
        BTreeMap::from([("height".to_owned(), VariableValue::Float(35.0))]),
    );
    resolved.bindings.node_values.insert(
        occ_inst.clone(),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(90.0))]),
    );

    let doc = make_doc(
        vec!["row"],
        vec![row, c1, c2, lbl, lbl_styled, inst_placeholder],
    );
    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("bound variable layout succeeds");

    let c1_b = map[&OccurrenceId::new("c1")];
    assert_approx(c1_b.x, 16.0, "c1.x honors padding.left");
    assert_approx(c1_b.y, 10.0, "c1.y honors padding shorthand");
    assert_approx(c1_b.width, 80.0, "c1.w honors width binding");

    let c2_b = map[&OccurrenceId::new("c2")];
    assert_approx(c2_b.x, 120.0, "c2.x honors 24px gap");
    assert_approx(c2_b.width, 50.0, "c2.w honors min_width binding");

    let lbl_b = map[&OccurrenceId::new("lbl")];
    assert_approx(lbl_b.x, 194.0, "lbl.x honors 24px gap");
    assert_approx(lbl_b.width, 60.0, "lbl.w honors text.font_size=20");
    assert_approx(lbl_b.height, 24.0, "lbl.h honors text.font_size=20");

    let lbl_s_b = map[&OccurrenceId::new("lbl-styled")];
    assert_approx(lbl_s_b.x, 278.0, "lbl-styled.x");
    assert_approx(
        lbl_s_b.width,
        45.0,
        "lbl-styled.w honors resolved_styles=15",
    );
    assert_approx(
        lbl_s_b.height,
        18.0,
        "lbl-styled.h honors resolved_styles=15",
    );

    let inst_b = map[&occ_inst];
    assert_approx(inst_b.x, 347.0, "inst.x");
    assert_approx(inst_b.width, 90.0, "occ override beats unscoped fallback");
    assert_approx(inst_b.height, 35.0, "source_node_id fallback applies");

    let row_b = map[&OccurrenceId::new("row")];
    assert_approx(row_b.width, 447.0, "row.w");
    assert_approx(row_b.height, 55.0, "row.h");

    // End-to-end real VariableCollection -> expand_scene -> resolve_view_bindings -> layout.
    let mut e2e_row = make_frame("e2e-row", 0.0, 0.0, 0.0, 0.0, vec!["e2e-a", "e2e-b"]);
    e2e_row.layout_sizing_h = SizingMode::Hug;
    e2e_row.layout_sizing_v = SizingMode::Hug;
    e2e_row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 0.0,
        ..Default::default()
    });
    e2e_row
        .variable_bindings
        .fields
        .insert("gap".to_owned(), "space.md".to_owned());
    let e2e_a = make_rect("e2e-a", 0.0, 0.0, 50.0, 20.0);
    let e2e_b = make_rect("e2e-b", 0.0, 0.0, 60.0, 20.0);

    let mut e2e_doc = make_doc(vec!["e2e-row"], vec![e2e_row, e2e_a, e2e_b]);
    e2e_doc.collections.insert(
        "space".to_owned(),
        VariableCollection {
            name: "space".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "md".to_owned(),
                VariableDef {
                    name: "md".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Float(24.0),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    let e2e_instances =
        expand_scene(&e2e_doc, &NodeId::new("page-1")).expect("expand scene succeeds");
    let (e2e_tokens, e2e_bindings) = resolve_view_bindings(&e2e_doc, &e2e_instances, None)
        .expect("resolve view bindings succeeds");
    let e2e_resolved = ResolvedView {
        active_modes: e2e_tokens.active_modes.clone(),
        tokens: e2e_tokens,
        bindings: e2e_bindings,
        instances: e2e_instances,
        ..Default::default()
    };
    let e2e_map = TaffyLayoutEngine
        .compute_layout(
            &e2e_doc,
            &NodeId::new("page-1"),
            &e2e_resolved,
            &MockTextShaper,
        )
        .expect("e2e variable collection layout succeeds");
    let e2e_occ_row = OccurrenceId::new("e2e-row");
    let e2e_occ_a = e2e_occ_row.child("e2e-a");
    let e2e_occ_b = e2e_occ_row.child("e2e-b");
    assert_approx(e2e_map[&e2e_occ_a].x, 0.0, "e2e a.x");
    assert_approx(
        e2e_map[&e2e_occ_b].x,
        74.0,
        "e2e b.x honors resolved 24px gap",
    );
    assert_approx(e2e_map[&e2e_occ_row].width, 134.0, "e2e row.w");

    // Occurrence-specific shorthand overrides flat per-side/per-corner fallback, and raw scoped child resolves without an ExpandedInstance.
    let pad_root = make_frame("pad-root", 0.0, 0.0, 200.0, 100.0, vec!["pad-box"]);
    let mut pad_box = make_frame("pad-box", 0.0, 0.0, 0.0, 0.0, vec!["pad-child"]);
    pad_box.layout_sizing_h = SizingMode::Hug;
    pad_box.layout_sizing_v = SizingMode::Hug;
    pad_box.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(0.0),
        ..Default::default()
    });
    let pad_child = make_rect("pad-child", 0.0, 0.0, 30.0, 20.0);

    let scoped_pad_box = OccurrenceId::new("pad-root").child("pad-box");
    let scoped_pad_child = scoped_pad_box.child("pad-child");

    let mut prec_resolved = ResolvedView::default();
    prec_resolved.bindings.node_values.insert(
        OccurrenceId::new("pad-box"),
        BTreeMap::from([
            ("padding.left".to_owned(), VariableValue::Float(4.0)),
            (
                "corner_radius.top_left".to_owned(),
                VariableValue::Float(4.0),
            ),
        ]),
    );
    prec_resolved.bindings.node_values.insert(
        scoped_pad_box.clone(),
        BTreeMap::from([
            ("padding".to_owned(), VariableValue::Float(16.0)),
            ("corner_radius".to_owned(), VariableValue::Float(12.0)),
        ]),
    );
    prec_resolved.bindings.node_values.insert(
        scoped_pad_child.clone(),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(50.0))]),
    );

    let prec_doc = make_doc(vec!["pad-root"], vec![pad_root, pad_box, pad_child]);
    let root_occ = resolve_root_occurrence(&prec_doc, &prec_resolved, &NodeId::new("pad-root"))
        .expect("root resolves");
    assert_eq!(
        root_occ.children,
        vec![(scoped_pad_box.clone(), NodeId::new("pad-box"))]
    );
    let resolved_pad = resolve_occurrence(
        &prec_doc,
        &prec_resolved,
        &scoped_pad_box,
        &NodeId::new("pad-box"),
    )
    .expect("scoped raw box resolves");
    assert_approx(
        resolved_pad.node.auto_layout.as_ref().unwrap().padding.left,
        16.0,
        "occ shorthand padding overrides flat padding.left",
    );
    assert_approx(
        resolved_pad.node.corner_radii.top_left,
        12.0,
        "occ shorthand corner_radius overrides flat corner_radius.top_left",
    );
    assert_eq!(
        resolved_pad.children,
        vec![(scoped_pad_child.clone(), NodeId::new("pad-child"))]
    );
    let resolved_child = resolve_occurrence(
        &prec_doc,
        &prec_resolved,
        &scoped_pad_child,
        &NodeId::new("pad-child"),
    )
    .expect("scoped raw child resolves without ExpandedInstance");
    assert_approx(resolved_child.node.width, 50.0, "scoped raw child width");

    let prec_map = TaffyLayoutEngine
        .compute_layout(
            &prec_doc,
            &NodeId::new("page-1"),
            &prec_resolved,
            &MockTextShaper,
        )
        .expect("precedence layout succeeds");
    assert_approx(prec_map[&scoped_pad_child].x, 16.0, "scoped child x=16");
    assert_approx(prec_map[&scoped_pad_child].y, 16.0, "scoped child y=16");
    assert_approx(prec_map[&scoped_pad_child].width, 50.0, "scoped child w=50");
    assert_approx(
        prec_map[&scoped_pad_box].width,
        82.0,
        "scoped box w=16+50+16",
    );
    assert_approx(
        prec_map[&scoped_pad_box].height,
        52.0,
        "scoped box h=16+20+16",
    );
}

#[test]
fn unified_occurrence_lookup_handles_hierarchical_and_source_id_instances() {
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
        ..Default::default()
    });
    let eff_label = make_rect("btn-label", 0.0, 0.0, 64.0, 20.0);

    let occ_inst = OccurrenceId::new("root").child("inst-a");
    let occ_label = occ_inst.child("label");

    let mut resolved_node_id = ResolvedView::default();
    resolved_node_id.instances.insert(
        occ_inst.clone(),
        ExpandedInstance {
            occurrence_id: occ_inst.clone(),
            source_node_id: NodeId::new("inst-a"),
            component_id: Some(NodeId::new("btn-comp")),
            parent: Some(OccurrenceId::new("root")),
            children: vec![occ_label.clone()],
            effective_node: eff_btn,
        },
    );
    resolved_node_id.instances.insert(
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

    let doc_node_id = make_doc(vec!["root"], vec![root, inst_placeholder]);
    let map_node_id = TaffyLayoutEngine
        .compute_layout(
            &doc_node_id,
            &NodeId::new("page-1"),
            &resolved_node_id,
            &MockTextShaper,
        )
        .expect("hierarchical node-id layout succeeds");

    assert_approx(map_node_id[&occ_label].x, 18.0, "hier label.x");
    assert_approx(map_node_id[&occ_label].y, 18.0, "hier label.y");
    assert_approx(map_node_id[&occ_inst].width, 84.0, "hier inst.w");
    assert_approx(map_node_id[&occ_inst].height, 40.0, "hier inst.h");
    assert_approx(
        map_node_id[&OccurrenceId::new("root")].width,
        100.0,
        "hier root.w",
    );
    assert_approx(
        map_node_id[&OccurrenceId::new("root")].height,
        56.0,
        "hier root.h",
    );

    let mut home_node = make_frame("n-home", 0.0, 0.0, 0.0, 0.0, vec!["n-btn"]);
    home_node.source_id = Some(SourceId::new_unchecked("screen.home"));
    home_node.layout_sizing_h = SizingMode::Hug;
    home_node.layout_sizing_v = SizingMode::Hug;
    home_node.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        padding: Padding::uniform(12.0),
        ..Default::default()
    });
    let mut btn_node = make_frame("n-btn", 0.0, 0.0, 0.0, 0.0, vec![]);
    btn_node.source_id = Some(SourceId::new_unchecked("btn"));
    btn_node.kind = NodeKind::Instance;

    let mut eff_src_btn = make_frame("n-btn-comp", 0.0, 0.0, 0.0, 0.0, vec![]);
    eff_src_btn.layout_sizing_h = SizingMode::Hug;
    eff_src_btn.layout_sizing_v = SizingMode::Hug;
    eff_src_btn.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(6.0),
        ..Default::default()
    });
    let eff_src_label = make_rect("n-label", 0.0, 0.0, 80.0, 24.0);

    let occ_home = OccurrenceId::new("screen.home");
    let occ_btn = occ_home.child("btn");
    let occ_btn_label = occ_btn.child("label");

    let mut resolved_src = ResolvedView::default();
    resolved_src.instances.insert(
        occ_home.clone(),
        ExpandedInstance {
            occurrence_id: occ_home.clone(),
            source_node_id: NodeId::new("n-home"),
            component_id: None,
            parent: None,
            children: vec![occ_btn.clone()],
            effective_node: home_node.clone(),
        },
    );
    resolved_src.instances.insert(
        occ_btn.clone(),
        ExpandedInstance {
            occurrence_id: occ_btn.clone(),
            source_node_id: NodeId::new("n-btn"),
            component_id: Some(NodeId::new("n-btn-comp")),
            parent: Some(occ_home.clone()),
            children: vec![occ_btn_label.clone()],
            effective_node: eff_src_btn,
        },
    );
    resolved_src.instances.insert(
        occ_btn_label.clone(),
        ExpandedInstance {
            occurrence_id: occ_btn_label.clone(),
            source_node_id: NodeId::new("n-label"),
            component_id: None,
            parent: Some(occ_btn.clone()),
            children: Vec::new(),
            effective_node: eff_src_label,
        },
    );

    let doc_src = make_doc(vec!["n-home"], vec![home_node, btn_node]);
    let map_src = TaffyLayoutEngine
        .compute_layout(
            &doc_src,
            &NodeId::new("page-1"),
            &resolved_src,
            &MockTextShaper,
        )
        .expect("source-id keyed layout succeeds");

    assert_approx(map_src[&occ_btn_label].x, 18.0, "src label.x");
    assert_approx(map_src[&occ_btn_label].y, 18.0, "src label.y");
    assert_approx(map_src[&occ_btn].width, 92.0, "src btn.w");
    assert_approx(map_src[&occ_btn].height, 36.0, "src btn.h");
    assert_approx(map_src[&occ_home].width, 116.0, "src home.w");
    assert_approx(map_src[&occ_home].height, 60.0, "src home.h");
}

#[test]
fn ancestor_rotation_and_flip_compose_into_descendant_render_bounds_and_world_transforms() {
    let mut rot_parent = make_frame("rot-parent", 100.0, 50.0, 200.0, 100.0, vec!["rot-child"]);
    rot_parent.rotation = 90.0;
    let rot_child = make_rect("rot-child", 10.0, 20.0, 40.0, 20.0);

    let mut flip_parent = make_frame("flip-parent", 0.0, 0.0, 100.0, 50.0, vec!["flip-child"]);
    flip_parent.flip_x = true;
    flip_parent.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding {
            top: 5.0,
            right: 0.0,
            bottom: 0.0,
            left: 10.0,
        },
        ..Default::default()
    });
    let flip_child = make_rect("flip-child", 0.0, 0.0, 20.0, 10.0);

    let doc = make_doc(
        vec!["rot-parent", "flip-parent"],
        vec![rot_parent, rot_child, flip_parent, flip_child],
    );
    let resolved = ResolvedView::default();
    let layouts = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("transformed layout succeeds");
    let transforms = compute_world_transforms(&doc, &NodeId::new("page-1"), &resolved, &layouts)
        .expect("world transforms succeed");

    let rot_child_box = layouts[&OccurrenceId::new("rot-child")];
    assert_approx(rot_child_box.render_x, 210.0, "rot-child.rx");
    assert_approx(rot_child_box.render_y, 10.0, "rot-child.ry");
    assert_approx(rot_child_box.render_width, 20.0, "rot-child.rw");
    assert_approx(rot_child_box.render_height, 40.0, "rot-child.rh");

    let rot_parent_tf = transforms[&OccurrenceId::new("rot-parent")];
    assert_approx(rot_parent_tf.m00, 0.0, "rot-parent.m00");
    assert_approx(rot_parent_tf.m01, -1.0, "rot-parent.m01");
    assert_approx(rot_parent_tf.m02, 250.0, "rot-parent.m02");
    assert_approx(rot_parent_tf.m10, 1.0, "rot-parent.m10");
    assert_approx(rot_parent_tf.m11, 0.0, "rot-parent.m11");
    assert_approx(rot_parent_tf.m12, 0.0, "rot-parent.m12");

    let rot_child_tf = transforms[&OccurrenceId::new("rot-child")];
    assert_approx(rot_child_tf.m00, 0.0, "rot-child.m00");
    assert_approx(rot_child_tf.m01, -1.0, "rot-child.m01");
    assert_approx(rot_child_tf.m02, 230.0, "rot-child.m02");
    assert_approx(rot_child_tf.m10, 1.0, "rot-child.m10");
    assert_approx(rot_child_tf.m11, 0.0, "rot-child.m11");
    assert_approx(rot_child_tf.m12, 10.0, "rot-child.m12");
    let (rc_x, rc_y) = transform_point_2d(rot_child_tf, 40.0, 20.0);
    assert_approx(rc_x, 210.0, "rot-child transformed corner x");
    assert_approx(rc_y, 50.0, "rot-child transformed corner y");

    let flip_child_box = layouts[&OccurrenceId::new("flip-child")];
    assert_approx(flip_child_box.render_x, 70.0, "flip-child.rx");
    assert_approx(flip_child_box.render_y, 5.0, "flip-child.ry");
    assert_approx(flip_child_box.render_width, 20.0, "flip-child.rw");
    assert_approx(flip_child_box.render_height, 10.0, "flip-child.rh");

    let flip_child_tf = transforms[&OccurrenceId::new("flip-child")];
    assert_approx(flip_child_tf.m00, -1.0, "flip-child.m00");
    assert_approx(flip_child_tf.m02, 90.0, "flip-child.m02");
    assert_approx(flip_child_tf.m11, 1.0, "flip-child.m11");
    assert_approx(flip_child_tf.m12, 5.0, "flip-child.m12");

    let mut zero_box = make_rect("zero-box", 10.0, 20.0, 50.0, 50.0);
    zero_box.flip_x = true;
    let zero_doc = make_doc(vec!["zero-box"], vec![zero_box]);
    let zero_layouts = BTreeMap::from([(
        OccurrenceId::new("zero-box"),
        LayoutBox {
            x: 10.0,
            y: 20.0,
            width: 0.0,
            height: 0.0,
            ..Default::default()
        },
    )]);
    let zero_tfs =
        compute_world_transforms(&zero_doc, &NodeId::new("page-1"), &resolved, &zero_layouts)
            .expect("zero-box world transforms succeed");
    assert_approx(
        zero_tfs[&OccurrenceId::new("zero-box")].m02,
        10.0,
        "0x0 layout box preserved without fallback to authored width",
    );
}

#[test]
fn structural_instance_beats_sibling_binding_alias_and_merges_bindings() {
    let root = make_frame("root", 0.0, 0.0, 300.0, 100.0, vec!["inst-node"]);
    let mut inst_placeholder = make_frame("inst-node", 0.0, 0.0, 0.0, 0.0, vec![]);
    inst_placeholder.kind = NodeKind::Instance;
    inst_placeholder.source_id = Some(SourceId::new_unchecked("btn-src"));

    let mut eff_btn = make_frame("btn-comp", 0.0, 0.0, 0.0, 0.0, vec![]);
    eff_btn.source_id = Some(SourceId::new_unchecked("btn-src"));
    eff_btn.layout_sizing_h = SizingMode::Hug;
    eff_btn.layout_sizing_v = SizingMode::Hug;
    eff_btn.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 0.0,
        padding: Padding::uniform(8.0),
        ..Default::default()
    });
    let eff_icon = make_rect("btn-icon", 0.0, 0.0, 16.0, 16.0);
    let eff_label = make_rect("btn-label", 0.0, 0.0, 60.0, 20.0);

    let occ_inst = OccurrenceId::new("root").child("btn-src");
    let occ_icon = occ_inst.child("icon");
    let occ_label = occ_inst.child("label");

    let mut resolved = ResolvedView::default();
    resolved.instances.insert(
        occ_inst.clone(),
        ExpandedInstance {
            occurrence_id: occ_inst.clone(),
            source_node_id: NodeId::new("inst-node"),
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
    resolved.bindings.node_values.insert(
        OccurrenceId::new("root").child("inst-node"),
        BTreeMap::from([("gap".to_owned(), VariableValue::Float(24.0))]),
    );

    let doc = make_doc(vec!["root"], vec![root, inst_placeholder]);

    let root_occ =
        resolve_root_occurrence(&doc, &resolved, &NodeId::new("root")).expect("root resolves");
    assert_eq!(
        root_occ.children,
        vec![(occ_inst.clone(), NodeId::new("inst-node"))]
    );
    let resolved_inst = resolve_occurrence(&doc, &resolved, &occ_inst, &NodeId::new("inst-node"))
        .expect("structural instance resolves");
    assert_eq!(resolved_inst.children.len(), 2);
    assert_approx(
        resolved_inst.node.auto_layout.as_ref().unwrap().gap,
        24.0,
        "sibling binding alias merges gap=24",
    );

    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("layout succeeds with structural instance and sibling binding alias");

    assert_approx(map[&occ_icon].x, 8.0, "icon.x");
    assert_approx(map[&occ_icon].y, 8.0, "icon.y");
    assert_approx(map[&occ_label].x, 48.0, "label.x honors merged 24px gap");
    assert_approx(map[&occ_label].y, 8.0, "label.y");
    assert_approx(map[&occ_inst].width, 116.0, "btn.w");
    assert_approx(map[&occ_inst].height, 36.0, "btn.h");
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

#[test]
fn materialize_node_bindings_applies_styles_and_visual_bindings() {
    let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
    let green = ColorRgba::new(0.0, 1.0, 0.0, 1.0);
    let blue = ColorRgba::new(0.0, 0.0, 1.0, 1.0);
    let yellow = ColorRgba::new(1.0, 1.0, 0.0, 1.0);
    let cyan = ColorRgba::new(0.0, 1.0, 1.0, 1.0);

    let mut box_node = make_rect("styled-box", 0.0, 0.0, 100.0, 50.0);
    box_node.strokes = vec![
        visible_stroke(3.0, StrokeAlign::Outside),
        Stroke {
            paint: Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::GradientLinear {
                    stops: vec![
                        GradientStop {
                            position: 0.0,
                            color: red,
                            token_ref: None,
                        },
                        GradientStop {
                            position: 1.0,
                            color: blue,
                            token_ref: None,
                        },
                    ],
                    transform: Transform2D::identity(),
                },
            },
            weight: 2.0,
            align: StrokeAlign::Center,
            ..Default::default()
        },
    ];

    let shadow_effect = Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.25),
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 8.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
    };

    let style_fill_paints = vec![
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: red,
                token_ref: None,
            },
        },
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::GradientLinear {
                stops: vec![
                    GradientStop {
                        position: 0.0,
                        color: red,
                        token_ref: None,
                    },
                    GradientStop {
                        position: 1.0,
                        color: blue,
                        token_ref: None,
                    },
                ],
                transform: Transform2D::identity(),
            },
        },
    ];

    let style_stroke_paints = vec![
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: green,
                token_ref: None,
            },
        },
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: red,
                token_ref: None,
            },
        },
    ];

    let mut resolved = ResolvedView::default();
    let occ_box = OccurrenceId::new("styled-box");
    resolved.bindings.resolved_styles.insert(
        occ_box.clone(),
        BTreeMap::from([
            (
                "fill".to_owned(),
                ResolvedStyleSnapshot {
                    style_name: "Surface".to_owned(),
                    style_kind: "paint".to_owned(),
                    paints: style_fill_paints,
                    ..Default::default()
                },
            ),
            (
                "stroke".to_owned(),
                ResolvedStyleSnapshot {
                    style_name: "Border".to_owned(),
                    style_kind: "paint".to_owned(),
                    paints: style_stroke_paints,
                    ..Default::default()
                },
            ),
            (
                "effect".to_owned(),
                ResolvedStyleSnapshot {
                    style_name: "Elevation".to_owned(),
                    style_kind: "effect".to_owned(),
                    effects: vec![shadow_effect.clone()],
                    ..Default::default()
                },
            ),
        ]),
    );
    resolved.bindings.node_values.insert(
        occ_box.clone(),
        BTreeMap::from([
            ("fills[0].color".to_owned(), VariableValue::Color(blue)),
            (
                "fills[1].stops[1].color".to_owned(),
                VariableValue::Color(yellow),
            ),
            ("strokes[0].color".to_owned(), VariableValue::Color(cyan)),
            ("opacity".to_owned(), VariableValue::Float(0.5)),
            ("stroke_weight".to_owned(), VariableValue::Float(4.0)),
            ("visible".to_owned(), VariableValue::Boolean(false)),
        ]),
    );

    let materialized =
        materialize_node_bindings(&box_node, &occ_box, Some(&box_node.id), &resolved);
    assert_eq!(materialized.fills.len(), 2);
    assert!(matches!(
        materialized.fills[0].kind,
        PaintKind::Solid { color, .. } if color == blue
    ));
    assert!(matches!(
        &materialized.fills[1].kind,
        PaintKind::GradientLinear { stops, .. } if stops[1].color == yellow
    ));
    assert_eq!(materialized.strokes.len(), 2);
    assert!(matches!(
        materialized.strokes[0].paint.kind,
        PaintKind::Solid { color, .. } if color == cyan
    ));
    assert!(matches!(
        materialized.strokes[1].paint.kind,
        PaintKind::Solid { color, .. } if color == red
    ));
    assert_eq!(materialized.strokes[0].align, StrokeAlign::Outside);
    assert_eq!(materialized.strokes[1].align, StrokeAlign::Center);
    assert_approx(materialized.strokes[0].weight, 4.0, "stroke[0].weight");
    assert_approx(materialized.strokes[1].weight, 4.0, "stroke[1].weight");
    assert_eq!(materialized.effects, vec![shadow_effect]);
    assert_approx(materialized.opacity, 0.5, "opacity");
    assert!(!materialized.visible);

    let mut single_stroke_node = make_rect("single-stroke", 0.0, 0.0, 100.0, 50.0);
    single_stroke_node.strokes = vec![visible_stroke(3.0, StrokeAlign::Outside)];
    let occ_single_stroke = OccurrenceId::new("single-stroke");
    let mut multi_stroke_resolved = ResolvedView::default();
    multi_stroke_resolved.bindings.resolved_styles.insert(
        occ_single_stroke.clone(),
        BTreeMap::from([(
            "stroke".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "MultiBorder".to_owned(),
                style_kind: "paint".to_owned(),
                paints: vec![
                    Paint {
                        visible: true,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        kind: PaintKind::Solid {
                            color: green,
                            token_ref: None,
                        },
                    },
                    Paint {
                        visible: true,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        kind: PaintKind::Solid {
                            color: yellow,
                            token_ref: None,
                        },
                    },
                ],
                ..Default::default()
            },
        )]),
    );
    let mat_multi_stroke = materialize_node_bindings(
        &single_stroke_node,
        &occ_single_stroke,
        Some(&single_stroke_node.id),
        &multi_stroke_resolved,
    );
    assert_eq!(mat_multi_stroke.strokes.len(), 2);
    assert!(matches!(
        mat_multi_stroke.strokes[0].paint.kind,
        PaintKind::Solid { color, .. } if color == green
    ));
    assert!(matches!(
        mat_multi_stroke.strokes[1].paint.kind,
        PaintKind::Solid { color, .. } if color == yellow
    ));
    assert_approx(
        mat_multi_stroke.strokes[0].weight,
        3.0,
        "multi-stroke[0].weight",
    );
    assert_eq!(mat_multi_stroke.strokes[0].align, StrokeAlign::Outside);
    assert_approx(
        mat_multi_stroke.strokes[1].weight,
        3.0,
        "multi-stroke[1].weight",
    );
    assert_eq!(mat_multi_stroke.strokes[1].align, StrokeAlign::Outside);

    let mut text_node = NodeRecord {
        id: NodeId::new("styled-text"),
        name: "styled-text".to_owned(),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Initial".to_owned(),
            default_style: TextStyle {
                color: Some(red),
                ..Default::default()
            },
            runs: vec![TextRun {
                start: 0,
                end: 4,
                style: TextStyle::default(),
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let occ_text = OccurrenceId::new("styled-text");
    let mut text_resolved = ResolvedView::default();
    text_resolved.bindings.resolved_styles.insert(
        occ_text.clone(),
        BTreeMap::from([
            (
                "fill".to_owned(),
                ResolvedStyleSnapshot {
                    style_name: "Ink".to_owned(),
                    style_kind: "paint".to_owned(),
                    paints: vec![Paint {
                        visible: true,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        kind: PaintKind::Solid {
                            color: green,
                            token_ref: None,
                        },
                    }],
                    ..Default::default()
                },
            ),
            (
                "text".to_owned(),
                ResolvedStyleSnapshot {
                    style_name: "Heading".to_owned(),
                    style_kind: "text".to_owned(),
                    text_style: Some(TextStyle {
                        font: FontSpec {
                            family: "IBM Plex Sans".to_owned(),
                            style: "Bold".to_owned(),
                            weight: 700,
                            italic: false,
                        },
                        font_size: 22.0,
                        line_height: LineHeight::Pixels(28.0),
                        letter_spacing: LetterSpacing::Pixels(0.5),
                        color: None,
                        color_token: None,
                        text_case: TextCase::Upper,
                        decoration: TextDecoration::Underline,
                        opentype_features: BTreeMap::from([("tnum".to_owned(), 1)]),
                    }),
                    ..Default::default()
                },
            ),
        ]),
    );
    text_resolved.bindings.node_values.insert(
        occ_text.clone(),
        BTreeMap::from([
            (
                "text.runs[0].color".to_owned(),
                VariableValue::Color(yellow),
            ),
            (
                "text.content".to_owned(),
                VariableValue::String("Updated".to_owned()),
            ),
        ]),
    );

    let mat_text =
        materialize_node_bindings(&text_node, &occ_text, Some(&text_node.id), &text_resolved);
    let td = mat_text.text.as_ref().expect("text data present");
    assert_eq!(td.content, "Updated");
    assert_eq!(td.default_style.font.family, "IBM Plex Sans");
    assert_eq!(td.default_style.font.weight, 700);
    assert_approx(td.default_style.font_size, 22.0, "text.font_size");
    assert_eq!(td.default_style.line_height, LineHeight::Pixels(28.0));
    assert_eq!(td.default_style.letter_spacing, LetterSpacing::Pixels(0.5));
    assert_eq!(td.default_style.color, Some(green));
    assert_eq!(td.default_style.text_case, TextCase::Upper);
    assert_eq!(td.default_style.decoration, TextDecoration::Underline);
    assert_eq!(td.default_style.opentype_features.get("tnum"), Some(&1));
    assert_eq!(td.runs[0].style.color, Some(yellow));

    text_node.fills.clear();
    let occ_empty = OccurrenceId::new("empty-fill");
    let mut empty_resolved = ResolvedView::default();
    empty_resolved.bindings.node_values.insert(
        occ_empty.clone(),
        BTreeMap::from([
            ("fill".to_owned(), VariableValue::Color(cyan)),
            ("text.color".to_owned(), VariableValue::Color(blue)),
        ]),
    );
    let mat_empty =
        materialize_node_bindings(&text_node, &occ_empty, Some(&text_node.id), &empty_resolved);
    assert_eq!(mat_empty.fills.len(), 1);
    assert!(matches!(
        mat_empty.fills[0].kind,
        PaintKind::Solid { color, .. } if color == cyan
    ));
    assert_eq!(
        mat_empty.text.as_ref().unwrap().default_style.color,
        Some(blue)
    );
}

#[test]
fn f53_oversized_grid_span_returns_error_instead_of_overflow() {
    let cases = [
        GridPlacement {
            row: Some(1),
            col: Some(1),
            row_span: 1,
            col_span: u32::MAX,
        },
        GridPlacement {
            row: Some(1),
            col: Some(1),
            row_span: 1,
            col_span: 40_000,
        },
        GridPlacement {
            row: Some(1),
            col: Some(30_000),
            row_span: 1,
            col_span: 5_000,
        },
        GridPlacement {
            row: Some(1),
            col: Some(1),
            row_span: 1,
            col_span: 0,
        },
        GridPlacement {
            row: Some(30_000),
            col: Some(1),
            row_span: 5_000,
            col_span: 1,
        },
        GridPlacement {
            row: Some(0),
            col: Some(1),
            row_span: 1,
            col_span: 1,
        },
    ];

    for gp in cases {
        let mut grid = make_frame("grid", 0.0, 0.0, 200.0, 100.0, vec!["cell"]);
        grid.auto_layout = Some(AutoLayout {
            mode: LayoutMode::Grid,
            grid_columns: vec![GridTrack::Fixed(50.0)],
            grid_rows: vec![GridTrack::Fixed(50.0)],
            ..Default::default()
        });
        let mut cell = make_rect("cell", 0.0, 0.0, 50.0, 50.0);
        cell.grid_placement = Some(gp);

        let doc = make_doc(vec!["grid"], vec![grid, cell]);
        let err = TaffyLayoutEngine
            .compute_layout(
                &doc,
                &NodeId::new("page-1"),
                &ResolvedView::default(),
                &MockTextShaper,
            )
            .expect_err("invalid grid placement must return error instead of overflowing");
        assert_eq!(err.code(), ErrorCode::LayoutError);
    }
}

#[test]
fn f58_render_bounds_cover_inside_stroked_line_and_blurred_overflowing_child() {
    let line_inside = NodeRecord {
        id: NodeId::new("line-inside"),
        name: "line-inside".to_owned(),
        kind: NodeKind::Line,
        width: 100.0,
        height: 0.0,
        strokes: vec![visible_stroke(8.0, StrokeAlign::Inside)],
        ..Default::default()
    };

    let mut arrow_stroke = visible_stroke(8.0, StrokeAlign::Inside);
    arrow_stroke.cap = StrokeCap::TriangleArrow;
    let line_arrow = NodeRecord {
        id: NodeId::new("line-arrow"),
        name: "line-arrow".to_owned(),
        kind: NodeKind::Line,
        width: 100.0,
        height: 0.0,
        strokes: vec![arrow_stroke],
        ..Default::default()
    };

    let mut blur_parent = make_frame(
        "blur-parent",
        0.0,
        0.0,
        100.0,
        100.0,
        vec!["overflow-child"],
    );
    blur_parent.clips_content = false;
    blur_parent.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 10.0 },
    }];
    let overflow_child = make_rect("overflow-child", 150.0, 10.0, 50.0, 40.0);

    let doc = make_doc(
        vec!["line-inside", "line-arrow", "blur-parent"],
        vec![line_inside, line_arrow, blur_parent, overflow_child],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("render bounds layout succeeds");

    let b_line = map[&OccurrenceId::new("line-inside")];
    assert!(
        b_line.render_height >= 8.0,
        "line-inside render_height should cover stroke weight: got {}",
        b_line.render_height
    );
    assert!(
        b_line.render_y <= -4.0,
        "line-inside render_y should extend by half stroke weight: got {}",
        b_line.render_y
    );

    let b_arrow = map[&OccurrenceId::new("line-arrow")];
    assert!(
        b_arrow.render_x <= -24.0,
        "line-arrow render_x should cover arrow length: got {}",
        b_arrow.render_x
    );
    assert!(
        b_arrow.render_x + b_arrow.render_width >= 124.0,
        "line-arrow right bound should cover arrow length: got {}",
        b_arrow.render_x + b_arrow.render_width
    );
    assert!(
        b_arrow.render_height >= 24.0,
        "line-arrow render_height should cover arrow head width: got {}",
        b_arrow.render_height
    );

    let b_blur = map[&OccurrenceId::new("blur-parent")];
    assert!(
        b_blur.render_x + b_blur.render_width >= 210.0,
        "blur-parent right bound should apply blur after unioning unclipped child: got {}",
        b_blur.render_x + b_blur.render_width
    );
    assert_approx(b_blur.render_x, -10.0, "blur-parent.rx");
    assert_approx(
        b_blur.render_x + b_blur.render_width,
        210.0,
        "blur-parent.right",
    );
}

#[test]
fn f77_layout_box_origin_reflects_ancestor_rotation_and_flip() {
    let mut rot_parent = make_frame("rot-parent", 100.0, 50.0, 200.0, 100.0, vec!["rot-child"]);
    rot_parent.rotation = 90.0;
    let rot_child = make_rect("rot-child", 10.0, 20.0, 40.0, 20.0);

    let mut flip_parent = make_frame("flip-parent", 0.0, 0.0, 100.0, 50.0, vec!["flip-child"]);
    flip_parent.flip_x = true;
    flip_parent.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding {
            top: 5.0,
            right: 0.0,
            bottom: 0.0,
            left: 10.0,
        },
        ..Default::default()
    });
    let flip_child = make_rect("flip-child", 0.0, 0.0, 20.0, 10.0);

    let doc = make_doc(
        vec!["rot-parent", "flip-parent"],
        vec![rot_parent, rot_child, flip_parent, flip_child],
    );
    let resolved = ResolvedView::default();
    let layouts = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("transformed layout succeeds");
    let transforms = compute_world_transforms(&doc, &NodeId::new("page-1"), &resolved, &layouts)
        .expect("world transforms succeed");

    let rot_child_box = layouts[&OccurrenceId::new("rot-child")];
    assert_approx(rot_child_box.x, 230.0, "rot-child.x");
    assert_approx(rot_child_box.y, 10.0, "rot-child.y");

    let flip_child_box = layouts[&OccurrenceId::new("flip-child")];
    assert_approx(flip_child_box.x, 90.0, "flip-child.x");
    assert_approx(flip_child_box.y, 5.0, "flip-child.y");

    let rot_child_tf = transforms[&OccurrenceId::new("rot-child")];
    assert_approx(rot_child_tf.m00, 0.0, "rot-child.m00");
    assert_approx(rot_child_tf.m01, -1.0, "rot-child.m01");
    assert_approx(rot_child_tf.m02, 230.0, "rot-child.m02");
    assert_approx(rot_child_tf.m10, 1.0, "rot-child.m10");
    assert_approx(rot_child_tf.m11, 0.0, "rot-child.m11");
    assert_approx(rot_child_tf.m12, 10.0, "rot-child.m12");

    let flip_child_tf = transforms[&OccurrenceId::new("flip-child")];
    assert_approx(flip_child_tf.m00, -1.0, "flip-child.m00");
    assert_approx(flip_child_tf.m01, 0.0, "flip-child.m01");
    assert_approx(flip_child_tf.m02, 90.0, "flip-child.m02");
    assert_approx(flip_child_tf.m10, 0.0, "flip-child.m10");
    assert_approx(flip_child_tf.m11, 1.0, "flip-child.m11");
    assert_approx(flip_child_tf.m12, 5.0, "flip-child.m12");
}

#[test]
fn f66_wrap_negative_gap_and_negative_bound_counter_axis_spacing() {
    let mut wrap = make_frame("wrap", 0.0, 0.0, 90.0, 0.0, vec!["i0", "i1", "i2", "i3"]);
    wrap.layout_sizing_h = SizingMode::Fixed;
    wrap.layout_sizing_v = SizingMode::Hug;
    wrap.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        wrap: true,
        gap: -10.0,
        counter_axis_spacing: Some(0.0),
        ..Default::default()
    });
    wrap.variable_bindings
        .fields
        .insert("counter_axis_spacing".to_owned(), "space.neg".to_owned());

    let i0 = make_rect("i0", 0.0, 0.0, 50.0, 20.0);
    let i1 = make_rect("i1", 0.0, 0.0, 50.0, 20.0);
    let i2 = make_rect("i2", 0.0, 0.0, 50.0, 20.0);
    let i3 = make_rect("i3", 0.0, 0.0, 50.0, 20.0);

    let mut doc = make_doc(vec!["wrap"], vec![wrap, i0, i1, i2, i3]);
    doc.collections.insert(
        "space".to_owned(),
        VariableCollection {
            name: "space".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "neg".to_owned(),
                VariableDef {
                    name: "neg".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Float(-6.0),
                    )]),
                    description: None,
                },
            )]),
        },
    );

    let instances = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene succeeds");
    let (tokens, bindings) =
        resolve_view_bindings(&doc, &instances, None).expect("resolve view bindings succeeds");
    let resolved = ResolvedView {
        active_modes: tokens.active_modes.clone(),
        tokens,
        bindings,
        instances,
        ..Default::default()
    };

    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("wrapped negative gap layout succeeds");

    let occ_wrap = OccurrenceId::new("wrap");
    let b0 = map[&occ_wrap.child("i0")];
    let b1 = map[&occ_wrap.child("i1")];
    let b2 = map[&occ_wrap.child("i2")];
    let b3 = map[&occ_wrap.child("i3")];

    assert_approx(b0.x, 0.0, "i0.x");
    assert_approx(b0.y, 0.0, "i0.y");
    assert_approx(b1.x, 40.0, "i1.x overlaps i0 by 10px");
    assert_approx(b1.y, 0.0, "i1.y");
    assert!(b1.x < b0.x + b0.width);

    assert_approx(b2.x, 0.0, "i2.x wraps to row 2");
    assert_approx(b2.y, 14.0, "i2.y overlaps row 1 by 6px");
    assert!(b2.y < b0.y + b0.height);

    assert_approx(b3.x, 40.0, "i3.x overlaps i2 by 10px");
    assert_approx(b3.y, 14.0, "i3.y");
    assert!(b3.x < b2.x + b2.width);

    assert_approx(map[&occ_wrap].height, 34.0, "wrap.h");
}
