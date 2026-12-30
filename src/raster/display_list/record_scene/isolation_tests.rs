use super::super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
use super::super::*;
use crate::ir::{ColorRgba, CornerRadii, Effect, Stroke, StrokeAlign, StrokeCap};
use crate::raster::display_list::DisplayList;

const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

fn tint(alpha: f32, blend_mode: BlendMode) -> Paint {
    Paint {
        blend_mode,
        opacity: alpha,
        ..solid(0.5)
    }
}

fn rect(id: &str, fills: Vec<Paint>, blend_mode: BlendMode) -> NodeRecord {
    let mut n = node(id, NodeKind::Rectangle, [1.0, 2.0, 10.0, 10.0], &[]);
    (n.fills, n.blend_mode) = (fills, blend_mode);
    n
}

fn round_frame(fills: Vec<Paint>, blend_mode: BlendMode) -> NodeRecord {
    let mut n = node("n", NodeKind::Frame, BOX, &["a"]);
    (n.fills, n.blend_mode, n.clips_content) = (fills, blend_mode, true);
    n.corner_radii = CornerRadii {
        top_left: 8.0,
        ..CornerRadii::default()
    };
    n
}

fn stroke(cap: StrokeCap, align: StrokeAlign) -> Stroke {
    Stroke {
        paint: solid(1.0),
        weight: 2.0,
        cap,
        align,
        ..Stroke::default()
    }
}

fn record(root: NodeRecord) -> DisplayList {
    let child = rect(
        "a",
        vec![tint(0.5, BlendMode::Normal)],
        BlendMode::PassThrough,
    );
    let list = record_root(vec![root, child], &ResolvedView::default(), "n");
    for (at, cmd) in list.commands.iter().enumerate() {
        if let PaintCmd::BeginSubtree { end_index, .. } = cmd {
            let end = &list.commands[*end_index as usize];
            assert_eq!(*end, PaintCmd::EndSubtree, "subtree at {at}");
        }
    }
    list
}

/// The commands of the node "n" without its subtree marks and those of its child.
fn tags(root: NodeRecord) -> Vec<&'static str> {
    let mut tags = command_tags(&record(root));
    tags.retain(|tag| !matches!(*tag, "begin" | "end"));
    tags
}

fn fill_modes(list: &DisplayList) -> Vec<(BlendMode, f32)> {
    let fills = list.commands.iter().filter_map(|cmd| match cmd {
        PaintCmd::FillPath {
            blend_mode,
            opacity,
            ..
        } => Some((*blend_mode, *opacity)),
        _ => None,
    });
    fills.collect()
}

#[test]
fn a_leaf_with_a_blending_fill_is_isolated_only_where_it_shows() {
    use BlendMode::{Multiply, Normal, PassThrough};
    let multiply = || tint(0.5, Multiply);
    for (fills, node_mode, expected) in [
        (vec![multiply()], PassThrough, vec!["fill"]),
        (vec![multiply()], Normal, vec!["fill"]),
        (vec![multiply(), multiply()], PassThrough, vec!["fill"; 2]),
        (
            vec![multiply(), multiply()],
            Normal,
            vec!["iso", "fill", "fill", "uniso"],
        ),
        // The opaque ground hides what lies below, and its own mode does not count.
        (
            vec![tint(1.0, Multiply), multiply()],
            Normal,
            vec!["fill"; 2],
        ),
    ] {
        let what = format!("{} fills, {node_mode:?}", fills.len());
        assert_eq!(tags(rect("n", fills, node_mode)), expected, "{what}");
    }
    let modes = |mode| fill_modes(&record(rect("n", vec![multiply()], mode)));
    assert_eq!(modes(PassThrough), [(Multiply, 0.5)]);
    assert_eq!(modes(Normal), [(Normal, 0.5)]);
}

#[test]
fn a_normal_parent_needs_no_layer_on_an_opaque_ground_it_clips_to() {
    let frame = |alpha: f32, clips| {
        let mut n = node("n", NodeKind::Frame, BOX, &["a"]);
        n.fills = vec![tint(alpha, BlendMode::Multiply)];
        (n.blend_mode, n.clips_content) = (BlendMode::Normal, clips);
        n
    };
    let direct = ["fill", "clip", "fill", "unclip"];
    assert_eq!(tags(frame(1.0, true)), direct);
    let isolated = ["iso", "fill", "clip", "fill", "unclip", "uniso"];
    assert_eq!(tags(frame(0.99, true)), isolated);
    assert_eq!(tags(frame(1.0, false)), ["iso", "fill", "fill", "uniso"]);

    let mut stroked = frame(1.0, true);
    stroked.strokes = vec![stroke(StrokeCap::None, StrokeAlign::Outside)];
    assert_eq!(
        tags(stroked.clone()),
        ["fill", "clip", "fill", "unclip", "stroke"]
    );
    stroked.strokes[0].paint.blend_mode = BlendMode::Multiply;
    assert_eq!(tags(stroked.clone())[0], "iso");
    stroked.strokes = vec![stroke(StrokeCap::None, StrokeAlign::Outside); 2];
    assert_eq!(tags(stroked)[0], "iso");

    let mut shadowed = frame(1.0, true);
    shadowed.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::default(),
            offset_x: 1.0,
            offset_y: 2.0,
            radius: 4.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: None,
    }];
    assert_eq!(tags(shadowed)[0], "iso");
}

#[test]
fn round_clips_isolate_fills_and_children_unless_the_ground_is_opaque() {
    use BlendMode::{Multiply, Normal, PassThrough};
    let direct = ["fill", "clip", "fill", "unclip"];
    let isolated = ["iso", "fill", "clip", "fill", "unclip", "uniso"];
    assert_eq!(
        tags(round_frame(vec![tint(0.5, Normal)], PassThrough)),
        isolated
    );
    assert_eq!(
        tags(round_frame(vec![tint(1.0, Normal)], PassThrough)),
        direct
    );
    // Its fill blends with what lies below the frame.
    assert_eq!(
        tags(round_frame(vec![tint(0.5, Multiply)], PassThrough)),
        direct
    );
    assert_eq!(
        tags(round_frame(Vec::new(), PassThrough)),
        ["iso", "clip", "fill", "unclip", "uniso"]
    );

    let mut open = round_frame(vec![tint(0.5, Normal)], PassThrough);
    open.clips_content = false;
    assert_eq!(tags(open), ["fill", "fill"]);
    let mut square = round_frame(vec![tint(0.5, Normal)], PassThrough);
    square.corner_radii = CornerRadii::default();
    assert_eq!(tags(square), direct);
    let mut childless = round_frame(vec![tint(0.5, Normal)], PassThrough);
    childless.children.clear();
    assert_eq!(tags(childless), ["fill"]);

    // The stroke lies on top of the layer, and an opacity goes around it.
    let mut faded = round_frame(vec![tint(0.5, Normal)], PassThrough);
    faded.strokes = vec![stroke(StrokeCap::None, StrokeAlign::Inside)];
    faded.opacity = 0.5;
    assert_eq!(
        tags(faded),
        [
            "pass", "iso", "fill", "clip", "fill", "unclip", "uniso", "stroke", "unpass"
        ]
    );
}

#[test]
fn a_round_clip_that_cuts_nothing_needs_no_layer() {
    let isolates = |fills: Vec<Paint>, place: [f32; 4], change: fn(&mut NodeRecord)| {
        let mut child = rect("a", vec![solid(0.5)], BlendMode::PassThrough);
        (child.transform.m02, child.transform.m12) = (place[0], place[1]);
        (child.width, child.height) = (place[2], place[3]);
        change(&mut child);
        let frame = round_frame(fills, BlendMode::PassThrough);
        let list = record_root(vec![frame, child], &ResolvedView::default(), "n");
        command_tags(&list).contains(&"iso")
    };
    let shadow = |child: &mut NodeRecord| {
        child.effects = vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::default(),
                offset_x: 0.0,
                offset_y: 0.0,
                radius: 9.0,
                spread: 0.0,
                show_shadow_behind_node: false,
            },
            color_token: None,
        }];
    };
    // The frame is 40 by 30, and only its top left corner is round, with a radius of 8.
    let middle = [12.0, 12.0, 10.0, 8.0];
    assert!(!isolates(Vec::new(), middle, |_| {}));
    assert!(!isolates(Vec::new(), [0.0, 10.0, 40.0, 20.0], |_| {}));
    assert!(isolates(Vec::new(), [1.0, 2.0, 10.0, 10.0], |_| {}));
    assert!(isolates(Vec::new(), [30.0, 12.0, 20.0, 8.0], |_| {}));
    // The frame's own fill lies in the corner.
    assert!(isolates(vec![tint(0.5, BlendMode::Normal)], middle, |_| {}));
    // What a shadow adds counts, and what nobody sees does not.
    assert!(isolates(Vec::new(), middle, shadow));
    let hidden = |child: &mut NodeRecord| child.fills[0].visible = false;
    // Its stroke starts at (7, 7); an acute corner of that weight would reach into the round one.
    let edge = |child: &mut NodeRecord| {
        child.strokes = vec![stroke(StrokeCap::None, StrokeAlign::Outside)];
    };
    assert!(!isolates(Vec::new(), [9.0, 9.0, 10.0, 8.0], edge));
    // The legs of its heads end 0.5 below the frame, 3.5 weights beside the line.
    let arrow = |child: &mut NodeRecord| {
        child.kind = NodeKind::Line;
        child.fills.clear();
        child.strokes = vec![stroke(StrokeCap::LineArrow, StrokeAlign::Center)];
    };
    assert!(isolates(Vec::new(), [15.0, 24.5, 15.0, 0.0], arrow));
    assert!(!isolates(Vec::new(), [0.0, 0.0, 40.0, 30.0], hidden));
}

#[test]
fn a_faded_leaf_with_one_paint_is_drawn_directly() {
    use BlendMode::{Multiply, Normal, PassThrough};
    let faded = |fills, mode| {
        let mut n = rect("n", fills, mode);
        n.opacity = 0.25;
        n
    };
    for mode in [PassThrough, Normal] {
        let list = record(faded(vec![tint(0.5, Normal)], mode));
        assert_eq!(command_tags(&list), ["begin", "fill", "end"], "{mode:?}");
        assert_eq!(fill_modes(&list), [(Normal, 0.125)], "{mode:?}");
    }
    let layered = ["pass", "fill", "unpass"];
    // Two paints in one draw are still two paints.
    let two = vec![tint(0.5, Normal), tint(1.0, Normal)];
    assert_eq!(tags(faded(two, PassThrough)), layered);
    assert_eq!(tags(faded(vec![tint(0.5, Multiply)], PassThrough)), layered);
    assert_eq!(tags(faded(vec![tint(0.5, Multiply)], Normal)), ["fill"]);
    assert_eq!(
        tags(faded(vec![tint(0.5, Normal)], Multiply)),
        ["iso", "fill", "uniso"]
    );
    let mut parent = node("n", NodeKind::Group, BOX, &["a"]);
    parent.opacity = 0.5;
    assert_eq!(tags(parent), layered);
}

/// Read from the text fields of material3 52798:24974 and the lines of 52798:24476 beside them.
#[test]
fn a_faded_node_with_only_a_stroke_keeps_its_layer_if_that_is_cut() {
    let faded = |kind, fills| {
        let mut n = node("n", kind, BOX, &[]);
        (n.opacity, n.fills) = (0.38, fills);
        n
    };
    let stroked = |kind, align| {
        let mut n = faded(kind, Vec::new());
        n.strokes = vec![stroke(StrokeCap::None, align)];
        tags(n)
    };
    let layered = ["pass", "stroke", "unpass"];
    for kind in [NodeKind::Frame, NodeKind::Rectangle] {
        assert_eq!(stroked(kind, StrokeAlign::Inside), layered, "{kind:?}");
    }
    assert_eq!(
        stroked(NodeKind::Rectangle, StrokeAlign::Center),
        ["stroke"]
    );
    assert_eq!(tags(faded(NodeKind::Frame, vec![solid(1.0)])), ["fill"]);
}

#[test]
fn a_faded_line_keeps_its_layer_only_where_its_caps_are_apart() {
    let line = |kind, cap, align| {
        let mut n = node("n", kind, BOX, &[]);
        (n.opacity, n.strokes) = (0.5, vec![stroke(cap, align)]);
        n
    };
    let vector = |path: &str, align| {
        let mut n = line(NodeKind::Vector, StrokeCap::TriangleArrow, align);
        n.vector = Some(crate::ir::VectorData {
            path_commands: vec![path.to_owned()],
            ..Default::default()
        });
        n
    };
    let (open, ring) = ("M0 0L40 30", "M0 0L40 0L40 30Z");
    assert_eq!(tags(vector(open, StrokeAlign::Center)), ["stroke"]);
    let layered = ["pass", "stroke", "unpass"];
    assert_eq!(tags(vector(ring, StrokeAlign::Center)), layered);
    let rect = line(
        NodeKind::Rectangle,
        StrokeCap::TriangleArrow,
        StrokeAlign::Inside,
    );
    assert_eq!(tags(rect), layered);
    let plain = line(NodeKind::Rectangle, StrokeCap::None, StrokeAlign::Center);
    assert_eq!(tags(plain), ["stroke"]);
}
