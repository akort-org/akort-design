use super::super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
use super::super::*;
use crate::ir::{ColorRgba, Effect, Stroke, StrokeAlign, StrokeCap};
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
    }];
    assert_eq!(tags(shadowed)[0], "iso");
}
