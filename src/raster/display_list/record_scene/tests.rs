use super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
use super::*;
use crate::ir::{AutoLayout, ColorRgba, Effect, LayoutBox, Stroke, StrokeAlign, VectorData};
use crate::raster::display_list::DisplayList;

const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }
}

fn drop_shadow() -> Effect {
    effect(EffectKind::DropShadow {
        color: ColorRgba::default(),
        offset_x: 1.0,
        offset_y: 2.0,
        radius: 4.0,
        spread: 0.0,
        show_shadow_behind_node: false,
    })
}

fn inner_shadow() -> Effect {
    effect(EffectKind::InnerShadow {
        color: ColorRgba::default(),
        offset_x: 1.0,
        offset_y: 2.0,
        radius: 4.0,
        spread: 0.0,
    })
}

fn filled(id: &str, red: f32) -> NodeRecord {
    let mut n = node(id, NodeKind::Rectangle, [1.0, 2.0, 10.0, 10.0], &[]);
    n.fills = vec![solid(red)];
    n
}

fn fill_reds(list: &DisplayList) -> Vec<f32> {
    list.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::FillPath {
                paint: crate::raster::display_list::ResolvedPaint::Solid(c),
                ..
            } => Some(c.r),
            _ => None,
        })
        .collect()
}

#[test]
fn frame_orders_effects_fills_clipped_children_and_deferred_strokes() {
    let mut root = node("root", NodeKind::Frame, BOX, &["a", "b"]);
    root.fills = vec![solid(0.25)];
    root.clips_content = true;
    root.effects = vec![
        inner_shadow(),
        drop_shadow(),
        effect(EffectKind::BackgroundBlur { radius: 6.0 }),
    ];
    root.strokes = vec![Stroke {
        paint: solid(1.0),
        weight: 2.0,
        align: StrokeAlign::Center,
        ..Stroke::default()
    }];
    root.auto_layout = Some(AutoLayout {
        reverse_z_index: true,
        ..AutoLayout::default()
    });
    let list = record_root(
        vec![root, filled("a", 0.5), filled("b", 0.75)],
        &ResolvedView::default(),
        "root",
    );
    assert_eq!(
        command_tags(&list),
        [
            "begin", "bgblur", "drop", "fill", "clip", "begin", "fill", "end", "begin", "fill",
            "end", "unclip", "inner", "stroke", "end"
        ]
    );
    assert_eq!(fill_reds(&list), [0.25, 0.75, 0.5]);
    assert!(matches!(
        list.commands[0],
        PaintCmd::BeginSubtree { end_index: 14, .. }
    ));
    assert!(matches!(
        list.commands[5],
        PaintCmd::BeginSubtree { end_index: 7, .. }
    ));
    let PaintCmd::FillPath { transform, .. } = &list.commands[6] else {
        panic!("expected child fill");
    };
    assert_eq!((transform.m02, transform.m12), (11.0, 22.0));
}

const FRAME_KINDS: [NodeKind; 5] = [
    NodeKind::Frame,
    NodeKind::Component,
    NodeKind::ComponentSet,
    NodeKind::Instance,
    NodeKind::Section,
];

fn record_styled(kind: NodeKind, clips: bool, children: &[&str]) -> DisplayList {
    let mut root = node("root", kind, BOX, children);
    root.clips_content = clips;
    root.fills = vec![solid(0.25)];
    root.strokes = vec![Stroke {
        paint: solid(1.0),
        weight: 2.0,
        align: StrokeAlign::Center,
        ..Stroke::default()
    }];
    root.effects = vec![drop_shadow(), inner_shadow()];
    for effect in &mut root.effects {
        if let EffectKind::DropShadow { spread, .. } | EffectKind::InnerShadow { spread, .. } =
            &mut effect.kind
        {
            *spread = 3.0;
        }
    }
    record_root(
        vec![root, filled("a", 0.5)],
        &ResolvedView::default(),
        "root",
    )
}

fn shadow_spreads(list: &DisplayList) -> Vec<f32> {
    list.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::DropShadow { spread, .. } | PaintCmd::InnerShadow { spread, .. } => {
                Some(*spread)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn frame_strokes_and_spread_depend_on_clipping() {
    for kind in FRAME_KINDS {
        let clipped = record_styled(kind, true, &["a"]);
        assert_eq!(
            command_tags(&clipped),
            [
                "begin", "drop", "fill", "clip", "begin", "fill", "end", "unclip", "inner",
                "stroke", "end"
            ],
            "{kind:?}"
        );
        assert_eq!(shadow_spreads(&clipped), [3.0, 3.0], "{kind:?}");

        let open = record_styled(kind, false, &["a"]);
        assert_eq!(
            command_tags(&open),
            [
                "begin", "iso", "drop", "uniso", "fill", "stroke", "begin", "fill", "end", "inner",
                "end"
            ],
            "{kind:?}"
        );
        assert_eq!(shadow_spreads(&open), [0.0, 0.0], "{kind:?}");
    }
}

#[test]
fn primitives_keep_spread_and_stroke_on_top_without_clipping() {
    for kind in [NodeKind::Rectangle, NodeKind::Ellipse] {
        let list = record_styled(kind, false, &[]);
        assert_eq!(
            command_tags(&list),
            ["begin", "drop", "fill", "inner", "stroke", "end"],
            "{kind:?}"
        );
        assert_eq!(shadow_spreads(&list), [3.0, 3.0], "{kind:?}");
    }
}

#[test]
fn layers_follow_blend_opacity_and_blur_rules() {
    let blurs = vec![
        effect(EffectKind::BackgroundBlur { radius: 6.0 }),
        effect(EffectKind::LayerBlur { radius: 3.0 }),
    ];
    let mut pass = filled("n", 0.5);
    (pass.opacity, pass.effects) = (0.5, blurs.clone());
    let list = record_root(vec![pass.clone()], &ResolvedView::default(), "n");
    assert_eq!(
        command_tags(&list),
        ["begin", "iso", "fill", "uniso", "end"]
    );
    let PaintCmd::PushIsolatedLayer {
        opacity,
        blend_mode,
        layer_blur_radius,
        bg_blurs,
        bounds_hint,
    } = &list.commands[1]
    else {
        panic!("expected a layer");
    };
    assert_eq!((*opacity, *layer_blur_radius), (0.5, Some(3.0)));
    assert_eq!((*blend_mode, bg_blurs.len()), (BlendMode::PassThrough, 1));
    // The node is 10 by 10, and the widest look of its blur reaches 3 * 1.5 * 35 / 32.
    assert_eq!(
        *bounds_hint,
        Some([-3.921875, -2.921875, 15.921875, 16.921875])
    );

    pass.blend_mode = BlendMode::Multiply;
    let list = record_root(vec![pass], &ResolvedView::default(), "n");
    assert_eq!(
        command_tags(&list),
        ["begin", "iso", "fill", "uniso", "end"]
    );
    assert!(matches!(
        &list.commands[1],
        PaintCmd::PushIsolatedLayer { blend_mode: BlendMode::Multiply, bg_blurs, .. }
            if bg_blurs.len() == 1 && bg_blurs[0].radius == 6.0
    ));

    let mut normal = filled("n", 0.5);
    normal.blend_mode = BlendMode::Normal;
    let leaf = record_root(vec![normal.clone()], &ResolvedView::default(), "n");
    assert_eq!(command_tags(&leaf), ["begin", "fill", "end"]);
    normal.opacity = 0.0;
    let hidden = record_root(vec![normal], &ResolvedView::default(), "n");
    assert!(hidden.commands.is_empty());
}

#[test]
fn sibling_masks_wrap_following_siblings_until_next_mask() {
    let mut alpha = filled("m1", 0.1);
    alpha.is_mask = true;
    let mut vector = node("m2", NodeKind::Rectangle, [0.0; 4], &[]);
    (vector.is_mask, vector.mask_kind) = (true, Some(MaskKind::Vector));
    let root = node("root", NodeKind::Group, BOX, &["m1", "a", "m2", "b"]);
    let list = record_root(
        vec![root, alpha, filled("a", 0.5), vector, filled("b", 0.75)],
        &ResolvedView::default(),
        "root",
    );
    assert_eq!(
        command_tags(&list),
        [
            "begin", "mask", "begin", "fill", "end", "masked", "begin", "fill", "end", "unmask",
            "mask", "masked", "begin", "fill", "end", "unmask", "end"
        ]
    );
    let PaintCmd::PushMaskGroup {
        kind: MaskKind::Vector,
        vector_mask: Some((path, _, _)),
    } = &list.commands[10]
    else {
        panic!("expected vector mask");
    };
    assert!(list.path(*path).unwrap().is_empty());
}

/// The kinds of the mask groups in `list`.
fn mask_kinds(list: &DisplayList) -> Vec<MaskKind> {
    let kinds = list.commands.iter().filter_map(|cmd| match cmd {
        PaintCmd::PushMaskGroup { kind, .. } => Some(*kind),
        _ => None,
    });
    kinds.collect()
}

#[test]
fn only_an_opaque_square_rect_that_covers_all_cuts_without_its_luminance() {
    let kind_of = |change: &dyn Fn(&mut NodeRecord)| {
        let mut mask = filled("m", 0.3);
        mask.kind = NodeKind::Rectangle;
        (mask.is_mask, mask.mask_kind) = (true, Some(MaskKind::Luminance));
        change(&mut mask);
        let root = node("root", NodeKind::Group, BOX, &["m", "a"]);
        let nodes = vec![root, mask, filled("a", 0.5)];
        mask_kinds(&record_root(nodes, &ResolvedView::default(), "root"))
    };
    assert_eq!(kind_of(&|_| {}), [MaskKind::Alpha]);
    let changes: [&dyn Fn(&mut NodeRecord); 7] = [
        &|mask| mask.width -= 1.0,
        &|mask| mask.rotation = 20.0,
        &|mask| mask.kind = NodeKind::Ellipse,
        &|mask| mask.fills[0].opacity = 0.6,
        &|mask| mask.fills.push(solid(0.5)),
        &|mask| mask.corner_radii.top_left = 4.0,
        &|mask| mask.effects = vec![effect(EffectKind::LayerBlur { radius: 3.0 })],
    ];
    for change in changes {
        assert_eq!(kind_of(change), [MaskKind::Luminance]);
    }
}

#[test]
fn a_vector_mask_cuts_with_its_drop_shadow_and_its_blur() {
    let tags_of = |effects: Vec<Effect>| {
        let mut mask = node("m", NodeKind::Rectangle, BOX, &[]);
        (mask.is_mask, mask.mask_kind) = (true, Some(MaskKind::Vector));
        (mask.fills, mask.effects) = (vec![solid(0.5)], effects);
        (mask.fills[0].opacity, mask.opacity) = (0.2, 0.3);
        let root = node("root", NodeKind::Group, BOX, &["m", "a"]);
        let nodes = vec![root, mask, filled("a", 0.5)];
        let list = record_root(nodes, &ResolvedView::default(), "root");
        let end = command_tags(&list).iter().position(|tag| *tag == "masked");
        let tags = command_tags(&list)[2..end.unwrap()].to_vec();
        let mut opacities = list.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::FillPath { opacity, .. } | PaintCmd::PushIsolatedLayer { opacity, .. } => {
                Some(*opacity)
            }
            _ => None,
        });
        assert!(opacities.all(|opacity| opacity == 1.0));
        (mask_kinds(&list)[0], tags)
    };
    let shadow = |visible| Effect {
        visible,
        ..effect(EffectKind::DropShadow {
            color: ColorRgba::default(),
            offset_x: 4.0,
            offset_y: 4.0,
            radius: 0.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        })
    };
    let blur = effect(EffectKind::LayerBlur { radius: 6.0 });
    let (alpha, vector) = (MaskKind::Alpha, MaskKind::Vector);
    assert_eq!(tags_of(vec![shadow(true)]), (alpha, vec!["drop", "fill"]));
    assert_eq!(tags_of(vec![blur]), (alpha, vec!["pass", "drop", "unpass"]));
    assert_eq!(tags_of(vec![shadow(false)]), (vector, vec![]));
}

#[test]
fn a_vector_mask_without_any_paint_hides_all_but_a_frame_with_a_child_cuts() {
    let cuts = |change: &dyn Fn(&mut NodeRecord)| {
        let mut mask = node("m", NodeKind::Rectangle, BOX, &[]);
        (mask.is_mask, mask.mask_kind) = (true, Some(MaskKind::Vector));
        change(&mut mask);
        let root = node("root", NodeKind::Group, BOX, &["m", "a"]);
        let nodes = vec![root, mask, filled("a", 0.5), filled("b", 0.5)];
        let list = record_root(nodes, &ResolvedView::default(), "root");
        let paths = list.commands.iter().find_map(|cmd| match cmd {
            PaintCmd::PushMaskGroup { vector_mask, .. } => *vector_mask,
            _ => None,
        });
        !list.path(paths.unwrap().0).unwrap().is_empty()
    };
    assert!(!cuts(&|_| {}));
    assert!(!cuts(&|mask| {
        mask.fills = vec![solid(0.5)];
        mask.fills[0].visible = false;
    }));
    assert!(cuts(&|mask| mask.fills = vec![solid(0.5)]));
    assert!(!cuts(&|mask| mask.kind = NodeKind::Frame));
    assert!(cuts(&|mask| {
        (mask.kind, mask.children) = (NodeKind::Frame, vec![NodeId::new("b")]);
    }));
}

#[test]
fn a_vector_mask_cuts_with_its_strokes() {
    let tags_of = |fills: Vec<Paint>, align: Option<StrokeAlign>| {
        let mut mask = node("m", NodeKind::Ellipse, BOX, &[]);
        (mask.is_mask, mask.mask_kind) = (true, Some(MaskKind::Vector));
        mask.fills = fills;
        mask.strokes = align
            .map(|align| Stroke {
                paint: Paint {
                    opacity: 0.2,
                    ..solid(0.5)
                },
                weight: 2.0,
                align,
                ..Stroke::default()
            })
            .into_iter()
            .collect();
        let root = node("root", NodeKind::Group, BOX, &["m", "a"]);
        let nodes = vec![root, mask, filled("a", 0.5)];
        let list = record_root(nodes, &ResolvedView::default(), "root");
        let end = command_tags(&list).iter().position(|tag| *tag == "masked");
        let tags = command_tags(&list)[2..end.unwrap()].to_vec();
        (mask_kinds(&list)[0], tags)
    };
    let filled = || vec![solid(0.5)];
    let (alpha, vector) = (MaskKind::Alpha, MaskKind::Vector);
    let (center, inside) = (StrokeAlign::Center, StrokeAlign::Inside);
    assert_eq!(tags_of(vec![], Some(center)), (alpha, vec!["stroke"]));
    assert_eq!(
        tags_of(filled(), Some(center)),
        (alpha, vec!["fill", "stroke"])
    );
    assert_eq!(tags_of(vec![], Some(inside)).0, alpha);
    // The outline already holds an inside stroke; without any paint it cuts alone.
    assert_eq!(tags_of(filled(), Some(inside)), (vector, vec![]));
    assert_eq!(tags_of(vec![], None), (vector, vec![]));
}

#[test]
fn vector_fills_keep_per_subpath_windings() {
    let mut v = node("v", NodeKind::Vector, BOX, &[]);
    v.fills = vec![solid(0.5)];
    v.vector = Some(VectorData {
        path_commands: vec![
            "M0 0L10 0L10 10Z".to_owned(),
            "M20 0L30 0L30 10Z".to_owned(),
        ],
        path_winding_rules: vec!["NONZERO".to_owned(), "EVENODD".to_owned()],
        ..VectorData::default()
    });
    let list = record_root(vec![v], &ResolvedView::default(), "v");
    let rules: Vec<_> = list
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::FillPath { fill_rule, .. } => Some(*fill_rule),
            _ => None,
        })
        .collect();
    assert_eq!(rules, [PathFillRule::NonZero, PathFillRule::EvenOdd]);
}

#[test]
fn image_fallback_and_cull_bounds() {
    let mut resolved = ResolvedView::default();
    resolved.layout.insert(
        OccurrenceId::new("img"),
        LayoutBox {
            x: 10.0,
            y: 20.0,
            width: 40.0,
            height: 30.0,
            render_x: 8.0,
            render_y: 18.0,
            render_width: 44.0,
            render_height: 34.0,
        },
    );
    let mut img = node("img", NodeKind::Image, BOX, &[]);
    let missing = record_root(vec![img.clone()], &resolved, "img");
    assert_eq!(command_tags(&missing), ["begin", "end"]);
    assert_eq!(missing.diagnostics[0].code, "MissingImageAsset");

    img.image_asset = Some("hash".to_owned());
    let list = record_root(vec![img], &resolved, "img");
    assert_eq!(command_tags(&list), ["begin", "fill", "end"]);
    assert!(matches!(
        list.commands[0],
        PaintCmd::BeginSubtree {
            cull_bounds: Some([8.0, 18.0, 52.0, 52.0]),
            end_index: 2
        }
    ));
}

#[test]
fn a_glass_says_how_it_is_drawn() {
    let blur = || vec![effect(EffectKind::BackgroundBlur { radius: 6.0 })];
    let specs = |nodes: Vec<NodeRecord>, root: &str| {
        let list = record_root(nodes, &ResolvedView::default(), root);
        let commands = list.commands.iter();
        let specs = commands.filter_map(|cmd| match cmd {
            PaintCmd::BackgroundBlur { spec, .. } => Some((spec.is_rect, spec.is_in_round_clip)),
            _ => None,
        });
        specs.collect::<Vec<_>>()
    };
    let mut glass = filled("n", 0.5);
    glass.effects = blur();
    assert_eq!(specs(vec![glass.clone()], "n"), [(true, false)]);
    let mut oval = glass.clone();
    oval.kind = NodeKind::Ellipse;
    assert_eq!(specs(vec![oval], "n"), [(false, false)]);

    let mut frame = filled("root", 1.0);
    (frame.kind, frame.clips_content) = (NodeKind::Frame, true);
    frame.children = vec![glass.id.clone()];
    assert_eq!(
        specs(vec![frame.clone(), glass.clone()], "root"),
        [(true, false)]
    );
    frame.corner_radii = crate::ir::CornerRadii::uniform(4.0);
    assert_eq!(specs(vec![frame, glass], "root"), [(true, true)]);
}

#[test]
fn a_glass_turned_by_half_is_as_upright_as_figma_stores_it() {
    let straight = |degrees: f32| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let turned = Transform2D {
            m00: cos,
            m01: -sin,
            m10: sin,
            m11: cos,
            ..Transform2D::identity()
        };
        crate::raster::effects::is_upright_glass(turned)
    };
    for degrees in [0.0, 90.0, 180.0, 270.0] {
        assert!(straight(degrees), "{degrees}");
    }
    assert!(!straight(0.1) && !straight(45.0));
}

#[test]
fn several_shadows_of_an_unclipped_frame_with_children_are_blended_first() {
    let blends = |edit: &dyn Fn(&mut NodeRecord)| {
        let mut card = node("card", NodeKind::Frame, BOX, &["a"]);
        card.fills = vec![solid(0.25)];
        card.effects = vec![drop_shadow(), drop_shadow()];
        edit(&mut card);
        let nodes = vec![card, filled("a", 0.5)];
        let list = record_root(nodes, &ResolvedView::default(), "card");
        let (mut is_open, mut inside, mut outside) = (false, 0, 0);
        for cmd in &list.commands {
            match cmd {
                PaintCmd::PushIsolatedLayer { .. } => is_open = true,
                PaintCmd::PopIsolatedLayer => is_open = false,
                PaintCmd::DropShadow { .. } if is_open => inside += 1,
                PaintCmd::DropShadow { .. } => outside += 1,
                PaintCmd::FillPath { .. } => assert!(!is_open),
                _ => {}
            }
        }
        (inside, outside)
    };
    assert_eq!(blends(&|_| {}), (2, 0));
    assert_eq!(blends(&|card| card.effects.truncate(1)), (1, 0));
    assert_eq!(blends(&|card| card.effects[1].visible = false), (1, 0));
    assert_eq!(blends(&|card| card.fills.clear()), (2, 0));
    assert_eq!(blends(&|card| card.kind = NodeKind::Group), (2, 0));
    assert_eq!(blends(&|card| card.children.clear()), (0, 2));
    assert_eq!(blends(&|card| card.clips_content = true), (0, 2));
    let multiplied = |card: &mut NodeRecord| card.effects[0].blend_mode = BlendMode::Multiply;
    assert_eq!(blends(&multiplied), (0, 2));

    // Even a hidden child still triggers drop shadow isolation on an unclipped container.
    let mut card = node("card", NodeKind::Frame, BOX, &["a"]);
    card.fills = vec![solid(0.25)];
    card.effects = vec![drop_shadow()];
    let mut hidden_child = filled("a", 0.5);
    hidden_child.visible = false;
    let list = record_root(vec![card, hidden_child], &ResolvedView::default(), "card");
    assert_eq!(
        command_tags(&list),
        ["begin", "iso", "drop", "uniso", "fill", "end"]
    );
}

#[test]
fn hard_shadow_with_spread_clamps_corner_radii_before_adding_spread() {
    let mut rect = node("r", NodeKind::RoundedRectangle, [0.0, 0.0, 80.0, 48.0], &[]);
    rect.fills = vec![solid(1.0)];
    rect.corner_radii = crate::ir::CornerRadii {
        top_left: 60.0,
        top_right: 0.0,
        bottom_right: 0.0,
        bottom_left: 0.0,
    };
    rect.effects = vec![effect(EffectKind::DropShadow {
        color: ColorRgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        },
        offset_x: 0.0,
        offset_y: 0.0,
        radius: 0.0,
        spread: 4.0,
        show_shadow_behind_node: false,
    })];
    let list = record_root(vec![rect], &ResolvedView::default(), "r");
    let source_path = list
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCmd::DropShadow {
                source: EffectSource::SpreadPath { spread_path, .. },
                ..
            } => Some(*spread_path),
            _ => None,
        })
        .expect("hard drop shadow spread path");
    let data = list.path(source_path).expect("path data");
    // Clamping TL=60 to h=48 before adding spread=4 gives radius 52 on [-4..84, -4..52], so MoveTo is at x=-4+52=48.
    let first_x = data.points[0][0];
    assert!(
        (first_x - 48.0).abs() < 1e-3,
        "expected top-left arc start at x=48.0 (r=48+4), got {first_x}"
    );
}
