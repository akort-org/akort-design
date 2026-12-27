use super::super::origin_tests::record_export;
use super::super::record_boolean::test_support::{node, solid};
use super::*;
use crate::ir::{CornerRadii, ImageScaleMode, NodeKind, NodeRecord, PaintKind, ResolvedView};

const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];
const WITHIN: [f32; 4] = [5.0, 5.0, 20.0, 20.0];
/// Reaches into round corners of 8.
const BESIDE: [f32; 4] = [1.0, 1.0, 20.0, 20.0];

fn filled(id: &str, xywh: [f32; 4], radius: f32) -> NodeRecord {
    NodeRecord {
        corner_radii: CornerRadii::uniform(radius),
        fills: vec![solid(0.5)],
        ..node(id, NodeKind::Rectangle, xywh, &[])
    }
}

fn image(id: &str, xywh: [f32; 4]) -> NodeRecord {
    let mut image = filled(id, xywh, 0.0);
    image.fills[0].kind = PaintKind::Image {
        asset_hash: "photo".to_owned(),
        scale_mode: ImageScaleMode::Fill,
        image_transform: None,
        scaling_factor: 1.0,
        filters: None,
        rotation: 0.0,
    };
    image
}

/// Whether the only image is drawn straight on the canvas, below a root of this kind.
fn is_direct(mut root: NodeRecord, children: Vec<NodeRecord>) -> bool {
    root.children = children.iter().map(|child| child.id.clone()).collect();
    let mut nodes = vec![root];
    nodes.extend(children);
    let list = record_export(nodes, &ResolvedView::default());
    let images = list.commands.iter().filter_map(|cmd| match paint_of(cmd) {
        Some(ResolvedPaint::Image { is_direct, .. }) => Some(*is_direct),
        _ => None,
    });
    let [only] = images.collect::<Vec<_>>()[..] else {
        panic!("{:?}", list.commands);
    };
    only
}

fn frame(radius: f32) -> NodeRecord {
    NodeRecord {
        kind: NodeKind::Frame,
        clips_content: true,
        ..filled("root", BOX, radius)
    }
}

fn group(blend_mode: BlendMode) -> NodeRecord {
    NodeRecord {
        blend_mode,
        ..node("root", NodeKind::Group, BOX, &[])
    }
}

#[test]
fn an_image_is_direct_where_no_layer_blend_mode_or_clip_comes_between() {
    assert!(
        is_direct(frame(0.0), vec![image("a", WITHIN)]),
        "nothing cut"
    );
    let whole = [0.0, 0.0, 40.0, 30.0];
    assert!(
        is_direct(frame(0.0), vec![image("a", whole)]),
        "the same size"
    );
    let beyond = [5.0, 5.0, 60.0, 20.0];
    assert!(!is_direct(frame(0.0), vec![image("a", beyond)]));
    let mut blending = image("a", WITHIN);
    blending.fills[0].blend_mode = BlendMode::Multiply;
    assert!(!is_direct(frame(0.0), vec![blending]));
    let faded = NodeRecord {
        opacity: 0.5,
        ..frame(0.0)
    };
    assert!(!is_direct(faded, vec![image("a", WITHIN)]));
}

/// Cells `on-cut-large`, `on-cut-normal` and `on-cut-mask` of Figma's third export.
#[test]
fn a_round_clip_a_plain_group_and_a_mask_that_cut_nothing_keep_an_image_direct() {
    let bare = |radius| NodeRecord {
        fills: Vec::new(),
        ..frame(radius)
    };
    for frame in [frame(8.0), bare(8.0)] {
        assert!(is_direct(frame.clone(), vec![image("a", WITHIN)]));
        assert!(!is_direct(frame, vec![image("a", BESIDE)]));
    }
    let beside = filled("b", BESIDE, 0.0);
    let both = vec![image("a", WITHIN), beside];
    assert!(!is_direct(bare(8.0), both), "the layer cuts the other one");

    let plain = group(BlendMode::Normal);
    assert!(is_direct(plain.clone(), vec![image("a", WITHIN)]));
    let mut blending = filled("b", BESIDE, 0.0);
    blending.fills[0].blend_mode = BlendMode::Multiply;
    let both = vec![image("a", WITHIN), blending];
    assert!(!is_direct(plain, both), "it blends within the group");
    let multiplied = group(BlendMode::Multiply);
    assert!(!is_direct(multiplied, vec![image("a", WITHIN)]));

    let mask = |xywh, opacity| {
        let mut mask = filled("m", xywh, 0.0);
        mask.is_mask = true;
        mask.mask_kind = Some(MaskKind::Alpha);
        mask.fills[0].opacity = opacity;
        mask
    };
    let masked = |mask| {
        is_direct(
            group(BlendMode::PassThrough),
            vec![mask, image("a", WITHIN)],
        )
    };
    assert!(masked(mask([0.0, 0.0, 40.0, 30.0], 1.0)));
    assert!(!masked(mask([0.0, 0.0, 40.0, 30.0], 0.5)));
    assert!(!masked(mask([0.0, 0.0, 20.0, 30.0], 1.0)));
}
