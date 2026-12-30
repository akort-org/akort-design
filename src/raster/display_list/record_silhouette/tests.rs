use super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
use super::*;
use crate::ir::{
    BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, EllipseArc, NodeKind, ResolvedView,
    Stroke,
};
use crate::raster::display_list::DisplayList;

const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

fn shadowed(kind: NodeKind, children: &[&str], spread: f32) -> NodeRecord {
    let mut root = node("root", kind, BOX, children);
    let color = ColorRgba::default();
    let kinds = [
        EffectKind::DropShadow {
            color,
            offset_x: 0.0,
            offset_y: 1.0,
            radius: 2.0,
            spread,
            show_shadow_behind_node: false,
        },
        EffectKind::InnerShadow {
            color,
            offset_x: 0.0,
            offset_y: 1.0,
            radius: 2.0,
            spread,
        },
    ];
    root.effects = kinds
        .map(|kind| Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
            color_token: None,
        })
        .into();
    root
}

fn rect(id: &str, xywh: [f32; 4], opacity: f32) -> NodeRecord {
    let mut n = node(id, NodeKind::Rectangle, xywh, &[]);
    n.fills = vec![solid(0.5)];
    n.fills[0].opacity = opacity;
    n
}

fn record(nodes: Vec<NodeRecord>) -> DisplayList {
    record_root(nodes, &ResolvedView::default(), "root")
}

fn shadows(list: &DisplayList) -> [(EffectSource, f32); 2] {
    let found: Vec<_> = list
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::DropShadow { source, spread, .. }
            | PaintCmd::InnerShadow { source, spread, .. } => Some((*source, *spread)),
            _ => None,
        })
        .collect();
    found.try_into().unwrap()
}

/// Scene box of a shadow that a single path casts.
fn path_box(list: &DisplayList, source: EffectSource) -> SceneBox {
    let (EffectSource::Path {
        path, transform, ..
    }
    | EffectSource::RoundRect {
        path, transform, ..
    }) = source
    else {
        panic!("expected a path, got {source:?}");
    };
    let [x0, y0, x1, y1] = list.path(path).unwrap().bounds;
    let [[x0, y0], [x1, y1]] = [[x0, y0], [x1, y1]].map(|p| to_scene(&transform, p));
    [x0, y0, x1, y1]
}

#[test]
fn content_casts_the_shadows_of_containers_without_a_fill() {
    for kind in [NodeKind::Frame, NodeKind::Instance, NodeKind::Group] {
        for clips in [true, false] {
            let mut root = shadowed(kind, &["a"], 3.0);
            root.clips_content = clips;
            // A clear fill is none at all, while the faint one of the child counts in full.
            root.fills = vec![solid(1.0)];
            root.fills[0].opacity = 0.0;
            let list = record(vec![root, rect("a", [1.0, 2.0, 10.0, 12.0], 0.25)]);
            for (source, spread) in shadows(&list) {
                assert_eq!(
                    path_box(&list, source),
                    [11.0, 22.0, 21.0, 34.0],
                    "{kind:?}"
                );
                assert_eq!(spread, 0.0);
            }
            assert!(list.booleans.is_empty());
        }
    }
}

#[test]
fn hidden_and_missing_content_casts_nothing() {
    for children in [vec![], vec![rect("a", [1.0, 2.0, 10.0, 12.0], 0.0)]] {
        let mut nodes = vec![shadowed(NodeKind::Frame, &["a"], 0.0)];
        nodes.extend(children);
        let list = record(nodes);
        for (source, _) in shadows(&list) {
            assert!(matches!(source, EffectSource::Path { path, .. }
                if list.path(path).unwrap().is_empty()));
        }
    }
}

#[test]
fn content_is_cut_by_the_clip_of_the_frame() {
    let mut root = shadowed(NodeKind::Frame, &["a"], 0.0);
    root.clips_content = true;
    let covering = rect("a", [-5.0, -5.0, 60.0, 50.0], 1.0);
    let list = record(vec![root.clone(), covering]);
    assert_eq!(
        path_box(&list, shadows(&list)[0].0),
        [10.0, 20.0, 50.0, 50.0]
    );

    let list = record(vec![root, rect("a", [30.0, 5.0, 20.0, 10.0], 1.0)]);
    assert!(matches!(shadows(&list)[0].0, EffectSource::Boolean(_)));
    assert!(matches!(
        list.booleans.as_slice(),
        [BooleanExpr::Combine { op: BooleanOp::Intersect, children }] if children.len() == 2
    ));
}

#[test]
fn a_filled_frame_casts_what_sticks_out_of_it_too() {
    let mut root = shadowed(NodeKind::Frame, &["a"], 3.0);
    root.fills = vec![solid(1.0)];
    let own_box = [10.0, 20.0, 50.0, 50.0];
    let inside = record(vec![root.clone(), rect("a", [1.0, 2.0, 10.0, 12.0], 1.0)]);
    assert_eq!(path_box(&inside, shadows(&inside)[0].0), own_box);

    let sticking_out = rect("a", [0.0, 20.0, 60.0, 40.0], 1.0);
    let list = record(vec![root.clone(), sticking_out.clone()]);
    assert_eq!(
        command_tags(&list),
        [
            "begin", "iso", "drop", "uniso", "fill", "begin", "fill", "end", "inner", "end"
        ]
    );
    let [drop, inner] = shadows(&list);
    assert_eq!(drop, inner);
    assert!(matches!(drop, (EffectSource::Boolean(_), 0.0)));
    assert!(matches!(
        list.booleans.as_slice(),
        [BooleanExpr::Combine { op: BooleanOp::Union, children }] if children.len() == 2
    ));

    root.clips_content = true;
    let list = record(vec![root, sticking_out]);
    assert_eq!(path_box(&list, shadows(&list)[0].0), own_box);
    assert_eq!(shadows(&list)[0].1, 3.0);
}

#[test]
fn strokes_of_an_unfilled_frame_cast_its_shadow() {
    let mut root = shadowed(NodeKind::Frame, &[], 0.0);
    root.strokes = vec![Stroke {
        paint: solid(1.0),
        weight: 2.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    }];
    let list = record(vec![root]);
    assert!(matches!(shadows(&list)[0].0, EffectSource::Boolean(_)));
    let codes: Vec<_> = list.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.is_empty(), "both come from the lattice: {codes:?}");
}

#[test]
fn without_a_fill_an_inner_shadow_falls_into_the_strokes_and_lies_on_them() {
    let mut root = shadowed(NodeKind::Rectangle, &[], 0.0);
    root.strokes = vec![Stroke {
        paint: solid(1.0),
        weight: 2.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    }];
    let tags = |list: &DisplayList| {
        let mut tags = command_tags(list);
        tags.retain(|tag| ["stroke", "inner"].contains(tag));
        tags
    };
    let list = record(vec![root.clone()]);
    let [_, (inner, _)] = shadows(&list);
    assert!(matches!(inner, EffectSource::Boolean(_)), "{inner:?}");
    assert_eq!(tags(&list), ["stroke", "inner"]);

    root.fills = vec![solid(1.0)];
    let list = record(vec![root]);
    let [_, (inner, _)] = shadows(&list);
    assert_eq!(path_box(&list, inner), [10.0, 20.0, 50.0, 50.0]);
    assert_eq!(tags(&list), ["inner", "stroke"]);
}

#[test]
fn spread_keeps_the_angles_and_the_share_of_the_hole_of_an_arc() {
    let mut root = shadowed(NodeKind::Ellipse, &[], 4.0);
    root.fills = vec![solid(1.0)];
    root.ellipse_arc = Some(EllipseArc {
        start_angle: 0.0,
        end_angle: std::f32::consts::PI,
        inner_radius: 0.5,
    });
    let list = record(vec![root]);
    let [(drop, _), _] = shadows(&list);
    let EffectSource::SpreadPath { spread_path, .. } = drop else {
        panic!("expected an outline of its own, got {drop:?}");
    };
    let outline = list.path(spread_path).unwrap();
    // The lower half of an ellipse of 48 by 38, whose cut stays in the middle.
    let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
    assert!(
        near(&outline.bounds, &[-4.0, 15.0, 44.0, 34.0]),
        "{:?}",
        outline.bounds
    );
    for end in [[8.0, 15.0], [32.0, 15.0]] {
        assert!(outline.points.iter().any(|p| near(p, &end)), "{end:?}");
    }
}

#[test]
fn shapes_apart_from_each_other_become_one_path() {
    let names = ["a", "b", "c"];
    let mut nodes = vec![shadowed(NodeKind::Frame, &names, 0.0)];
    for (id, x) in names.into_iter().zip([0.0, 10.0, 20.0]) {
        nodes.push(rect(id, [x, 3.0, 5.0, 5.0], 1.0));
    }
    let list = record(nodes);
    let (source, _) = shadows(&list)[0];
    assert_eq!(path_box(&list, source), [10.0, 23.0, 35.0, 28.0]);
    assert!(list.booleans.is_empty());
}

#[test]
fn spread_keeps_round_corners_round_and_square_ones_square() {
    let mut root = shadowed(NodeKind::Frame, &[], 4.0);
    root.fills = vec![solid(1.0)];
    root.clips_content = true;
    let list = record(vec![root.clone()]);
    assert!(shadows(&list).iter().all(|(source, spread)| {
        matches!(source, EffectSource::RoundRect { radius: 0.0, .. }) && *spread == 4.0
    }));

    root.corner_radii = CornerRadii {
        bottom_left: 0.0,
        ..CornerRadii::uniform(8.0)
    };
    let list = record(vec![root]);
    // The drop shadow grows by the spread, and the hole of the inner one shrinks.
    let outlines = [
        ([-4.0, -4.0, 44.0, 34.0], [8.0, -4.0], [-4.0, 34.0]),
        ([4.0, 4.0, 36.0, 26.0], [8.0, 4.0], [4.0, 26.0]),
    ];
    for ((source, spread), (bounds, shoulder, square)) in shadows(&list).into_iter().zip(outlines) {
        assert_eq!(spread, 4.0);
        let EffectSource::SpreadPath { spread_path, .. } = source else {
            panic!("expected an outline of its own, got {source:?}");
        };
        let outline = list.path(spread_path).unwrap();
        let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(near(&outline.bounds, &bounds), "{:?}", outline.bounds);
        for corner in [shoulder, square] {
            assert!(
                outline.points.iter().any(|p| near(p, &corner)),
                "{corner:?}"
            );
        }
    }
}

#[test]
fn only_convex_outlines_hide_what_lies_inside_them() {
    let identity = Transform2D::identity();
    let convex = |path: &PathData| Convex::of(path, PathFillRule::NonZero, &identity);
    let square = rect_path(10.0, 10.0);
    let outline = convex(&square).unwrap();
    assert!(outline.holds([0.0, 0.0, 10.0, 10.0]));
    assert!(!outline.holds([5.0, 5.0, 11.0, 6.0]));
    assert!(Convex::of(&square, PathFillRule::EvenOdd, &identity).is_none());

    let mut flipped = identity;
    flipped.m00 = -1.0;
    let outline = Convex::of(&square, PathFillRule::NonZero, &flipped).unwrap();
    assert!(outline.holds([-9.0, 1.0, -1.0, 9.0]));
    assert!(!outline.holds([1.0, 1.0, 9.0, 9.0]));

    let mut dented = rect_path(10.0, 10.0);
    dented.points[2] = [2.0, 2.0];
    assert!(convex(&dented).is_none());
}
