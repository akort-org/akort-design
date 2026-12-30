use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AutoLayout, BlendMode, ColorRgba, Effect, EffectKind, ExpandedInstance, FontSpec, GradientStop,
    LayoutMode, LetterSpacing, LineHeight, NodeId, NodeKind, NodeRecord, OccurrenceId, Padding,
    Paint, PaintKind, ResolvedStyleSnapshot, ResolvedView, SizingMode, SourceId, Stroke,
    StrokeAlign, TextCase, TextData, TextDecoration, TextRun, TextStyle, Transform2D,
    VariableValue,
};
use akort_design::layout::taffy_adapter::{
    compute_layout_with_limits, compute_world_transforms_with_limits,
};
use akort_design::layout::{TaffyLayoutEngine, materialize_node_bindings};
use akort_design::limits::DesignLimits;
use akort_design::traits::LayoutEngine;

use crate::common::{
    MockTextShaper, assert_approx, make_doc, make_frame, make_rect, visible_stroke,
};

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
                    interpolation: Default::default(),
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
        color_token: None,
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
                interpolation: Default::default(),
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
    assert!(matches!(materialized.fills[0].kind, PaintKind::Solid { color, .. } if color == blue));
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
                        ..TextStyle::default()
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
    assert_eq!(
        td.default_style.color,
        Some(red),
        "a fill style must not replace the explicit colour"
    );
    assert!(matches!(
        mat_text.fills[0].kind,
        PaintKind::Solid { color, .. } if color == green
    ));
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
fn compute_layout_and_world_transforms_honor_design_limits() {
    let root = make_frame("root", 0.0, 0.0, 200.0, 200.0, vec!["child1"]);
    let child1 = make_frame("child1", 10.0, 10.0, 150.0, 150.0, vec!["child2"]);
    let child2 = make_frame("child2", 10.0, 10.0, 100.0, 100.0, vec!["leaf"]);
    let leaf = make_rect("leaf", 10.0, 10.0, 40.0, 40.0);
    let doc = make_doc(vec!["root"], vec![root, child1, child2, leaf]);
    let page_id = NodeId::new("page-1");
    let resolved = ResolvedView::default();

    let ok_limits = DesignLimits {
        max_ast_depth: 4,
        ..DesignLimits::default()
    };
    let engine_layouts = TaffyLayoutEngine
        .compute_layout_with_limits(&doc, &page_id, &resolved, &MockTextShaper, &ok_limits)
        .expect("depth 3 fits within max_ast_depth=4");
    let fn_layouts =
        compute_layout_with_limits(&doc, &page_id, &resolved, &MockTextShaper, &ok_limits)
            .expect("free function succeeds with max_ast_depth=4");
    let ok_transforms =
        compute_world_transforms_with_limits(&doc, &page_id, &resolved, &fn_layouts, &ok_limits)
            .expect("world transforms succeed with max_ast_depth=4");
    assert_eq!(engine_layouts.len(), 4);
    assert_eq!(fn_layouts.len(), 4);
    assert_eq!(ok_transforms.len(), 4);

    let tight_limits = DesignLimits {
        max_ast_depth: 2,
        ..DesignLimits::default()
    };
    let engine_err = TaffyLayoutEngine
        .compute_layout_with_limits(&doc, &page_id, &resolved, &MockTextShaper, &tight_limits)
        .expect_err("engine must reject depth 3 > 2");
    let fn_err =
        compute_layout_with_limits(&doc, &page_id, &resolved, &MockTextShaper, &tight_limits)
            .expect_err("free function must reject depth 3 > 2");
    let tf_err =
        compute_world_transforms_with_limits(&doc, &page_id, &resolved, &fn_layouts, &tight_limits)
            .expect_err("world transforms must reject depth 3 > 2");
    for err in [engine_err, fn_err, tf_err] {
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: 3,
                max: 2
            }
        ));
    }

    let d2_root = make_frame("root", 0.0, 0.0, 100.0, 100.0, vec!["child1"]);
    let d2_child1 = make_frame("child1", 5.0, 5.0, 60.0, 60.0, vec!["leaf"]);
    let d2_leaf = make_rect("leaf", 5.0, 5.0, 20.0, 20.0);
    let d2_doc = make_doc(vec!["root"], vec![d2_root, d2_child1, d2_leaf]);
    let zero_limits = DesignLimits {
        max_ast_depth: 0,
        ..DesignLimits::default()
    };
    let clamped_layout_err =
        compute_layout_with_limits(&d2_doc, &page_id, &resolved, &MockTextShaper, &zero_limits)
            .expect_err("max_ast_depth=0 clamps to 1 and rejects depth 2");
    let clamped_tf_err = compute_world_transforms_with_limits(
        &d2_doc,
        &page_id,
        &resolved,
        &BTreeMap::new(),
        &zero_limits,
    )
    .expect_err("world transforms clamp max_ast_depth=0 to 1 and reject depth 2");
    for err in [clamped_layout_err, clamped_tf_err] {
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: 2,
                max: 1
            }
        ));
    }
}
