use std::collections::BTreeMap;

use akort_design::error::ErrorCode;
use akort_design::ir::{
    AutoLayout, BlendMode, ColorRgba, Effect, EffectKind, GridPlacement, GridTrack, LayoutBox,
    LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, Padding, ResolvedView, SizingMode,
    StrokeAlign, StrokeCap, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue,
};
use akort_design::layout::{TaffyLayoutEngine, compute_world_transforms, transform_point_2d};
use akort_design::scene::expand_scene;
use akort_design::traits::LayoutEngine;
use akort_design::variables::resolve_view_bindings;

use crate::common::{
    MockTextShaper, assert_approx, make_doc, make_frame, make_rect, visible_stroke,
};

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
        color_token: None,
    }];
    let mut blur = make_rect("blur", 20.0, 30.0, 100.0, 50.0);
    blur.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 6.0 },
        color_token: None,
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
fn f53_oversized_grid_span_returns_error_instead_of_overflow() {
    let cases = [
        GridPlacement {
            row: Some(1),
            col: Some(1),
            row_span: 1,
            col_span: u32::MAX,
            ..GridPlacement::default()
        },
        GridPlacement {
            row: Some(1),
            col: Some(1),
            row_span: 1,
            col_span: 40_000,
            ..GridPlacement::default()
        },
        GridPlacement {
            row: Some(1),
            col: Some(30_000),
            row_span: 1,
            col_span: 5_000,
            ..GridPlacement::default()
        },
        GridPlacement {
            row: Some(1),
            col: Some(1),
            row_span: 1,
            col_span: 0,
            ..GridPlacement::default()
        },
        GridPlacement {
            row: Some(30_000),
            col: Some(1),
            row_span: 5_000,
            col_span: 1,
            ..GridPlacement::default()
        },
        GridPlacement {
            row: Some(0),
            col: Some(1),
            row_span: 1,
            col_span: 1,
            ..GridPlacement::default()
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
        color_token: None,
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
    // The tips lie on the ends of the line; the heads are five weights long with equal sides.
    assert_approx(b_arrow.render_x, 0.0, "line-arrow.rx");
    assert_approx(
        b_arrow.render_x + b_arrow.render_width,
        100.0,
        "line-arrow.right",
    );
    assert!(
        (46.0..47.0).contains(&b_arrow.render_height),
        "line-arrow render_height should cover the width of the heads: got {}",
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
                    semantic: None,
                    usage: None,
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
