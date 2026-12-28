//! A node is recorded relative to the whole-pixel origin of its crop, wherever it lies on the page.
use super::record_boolean::test_support::{node, solid};
use super::*;
use crate::ir::{
    AkDesignDocument, BooleanOp, LayoutBox, NodeKind, NodeRecord, OccurrenceId, ResolvedView,
};
use crate::layout::resolve_root_occurrence;
use crate::limits::DesignLimits;
use crate::raster::transforms::StandaloneTarget;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

/// Records the first node as an export whose crop starts at the origin of that node.
pub(super) fn record_export(nodes: Vec<NodeRecord>, resolved: &ResolvedView) -> DisplayList {
    let (root, world) = (nodes[0].id.clone(), nodes[0].transform);
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        ..AkDesignDocument::default()
    };
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let inputs = RecordInputs {
        doc: &doc,
        resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(4 * 1024 * 1024),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let target = StandaloneTarget {
        occ: resolve_root_occurrence(&doc, resolved, &root).unwrap(),
        root_world_ts: world,
        parent_origin: None,
        crop_bounds: (world.m02, world.m12, 40.0, 20.0),
        ancestors: Vec::new(),
    };
    let recorded = record_node_display_list(inputs, &target, None, Some(1.0));
    recorded.unwrap().0
}

/// `b` hangs out of the translucent `a`, `c` has a box but no transform, and `d` has neither.
fn record_scene_at([x, y]: [f32; 2]) -> DisplayList {
    let shape = |id, kind, xywh, children: &[&str]| NodeRecord {
        fills: vec![solid(0.5)],
        clips_content: false,
        ..node(id, kind, xywh, children)
    };
    let root_box = [x, y, 40.0, 20.0];
    let mut a = shape("a", NodeKind::Frame, [4.0, 4.0, 2.0, 2.0], &["b"]);
    a.opacity = 0.5;
    let nodes = vec![
        shape("root", NodeKind::Frame, root_box, &["a", "c", "d"]),
        a,
        shape("b", NodeKind::Rectangle, [-3.0, 0.0, 9.0, 2.0], &[]),
        shape("c", NodeKind::Rectangle, [10.0, 10.0, 2.0, 2.0], &[]),
        shape("d", NodeKind::Rectangle, [7.0, 8.0, 2.0, 2.0], &[]),
    ];
    let mut resolved = ResolvedView::default();
    for (id, [dx, dy, width, height], has_transform) in [
        ("a", [4.0, 4.0, 2.0, 2.0], true),
        ("b", [1.0, 4.0, 9.0, 2.0], true),
        ("c", [10.0, 10.0, 2.0, 2.0], false),
    ] {
        let (x, y, id) = (x + dx, y + dy, OccurrenceId::new(id));
        if has_transform {
            let world = Transform2D {
                m02: x,
                m12: y,
                ..Transform2D::identity()
            };
            resolved.world_transforms.insert(id.clone(), world);
        }
        let layout = LayoutBox {
            x,
            y,
            width,
            height,
            render_x: x,
            render_y: y,
            render_width: width,
            render_height: height,
        };
        resolved.layout.insert(id, layout);
    }
    record_export(nodes, &resolved)
}

#[test]
fn a_node_far_out_on_the_page_records_like_one_at_the_origin() {
    for (at, near) in [
        ([18220.25, 9000.5], [0.25, 0.5]),
        ([-18220.25, -7.5], [-0.25, -0.5]),
    ] {
        let (far, expected) = (record_scene_at(at), record_scene_at(near));
        assert_eq!(far.crop_bounds, [near[0], near[1], 40.0, 20.0]);
        assert_eq!(far.page_origin, Some(at.map(f32::trunc)));
        assert_eq!(far.commands, expected.commands);

        let fills = far.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::FillPath { transform, .. } => Some(transform.m02 - near[0]),
            _ => None,
        });
        assert_eq!(fills.collect::<Vec<_>>(), [0.0, 4.0, 1.0, 10.0, 7.0]);
        // The boxes of `a`, `b` and `c`, and the region of the layer of `a`.
        let bounded = far.commands.iter().filter(|cmd| match cmd {
            PaintCmd::BeginSubtree { cull_bounds, .. } => cull_bounds.is_some(),
            PaintCmd::PushPassThroughLayer {
                roi_scene_bounds, ..
            } => roi_scene_bounds.is_some(),
            _ => false,
        });
        assert_eq!(bounded.count(), 4);
    }
}

#[test]
fn only_whole_pixels_of_a_finite_crop_origin_are_taken_off() {
    for (crop, origin) in [
        (18220.0, 18220.0),
        (18220.32, 18220.0),
        (-18220.32, -18220.0),
        (-0.3203, 0.0),
        (0.75, 0.0),
        (f32::NAN, 0.0),
        (f32::INFINITY, 0.0),
    ] {
        let found = whole_pixel_origin([crop, crop, 1.0, 1.0]);
        assert_eq!(found, [origin; 2], "{crop}");
        assert!(found[0] != 0.0 || found[0].is_sign_positive(), "{crop}");
    }
}

#[test]
fn operands_keep_their_place_in_a_boolean_that_the_page_rounds() {
    let root = node(
        "root",
        NodeKind::Frame,
        [32137.0, -435.0, 40.0, 20.0],
        &["shape"],
    );
    let shape_box = [7.251_907_3, 5.0, 20.0, 10.0];
    let mut shape = node("shape", NodeKind::BooleanOperation, shape_box, &["a"]);
    shape.boolean_op = Some(BooleanOp::Union);
    shape.fills = vec![solid(0.5)];
    let a = node(
        "a",
        NodeKind::Rectangle,
        [0.669_456_5, 0.606_604_64, 9.0, 8.0],
        &[],
    );
    let list = record_export(vec![root, shape, a], &ResolvedView::default());
    let [BooleanExpr::Combine { children, .. }] = list.booleans.as_slice() else {
        panic!("expected one Boolean");
    };
    let [BooleanExpr::Leaf { transform, .. }] = children.as_slice() else {
        panic!("expected one operand");
    };
    // The next f32 to 32144.2519073 is 32144.251953125, and the operand is not rounded once more.
    let place = [7.251_953 + 0.669_456_5, 5.0 + 0.606_604_64];
    let found = [transform.m02, transform.m12];
    assert!(
        (0..2).all(|axis| (found[axis] - place[axis]).abs() < 1e-5),
        "{found:?}"
    );
}
