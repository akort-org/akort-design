//! The shapes of a boolean scale with it whatever they state, as nothing outside the boolean can see them.

use akort_design::engine::compute_invalidation_closure;
use akort_design::ir::{
    AutoLayout, ConstraintAxis, Constraints, InstanceOverride, LayoutMode, NodeId, NodeKind,
    NodeRecord, OverrideValue, PreservedFigData, SizingMode,
};
use akort_design::split_io::compute_baseline_digests;

use crate::common::{make_doc, make_frame, make_rect};
use crate::figma_flex_rules::{Boxes, assert_box, instance_of_comp, layout_expanded, layout_plain};

fn container(id: &str, kind: NodeKind, [x, y, w, h]: [f32; 4], children: Vec<&str>) -> NodeRecord {
    let mut node = make_frame(id, x, y, w, h, children);
    node.kind = kind;
    node
}

fn stated(
    mut node: NodeRecord,
    horizontal: ConstraintAxis,
    vertical: ConstraintAxis,
) -> NodeRecord {
    node.constraints = Constraints {
        horizontal,
        vertical,
    };
    node
}

/// A 40x40 component around `boolean` with the shape `leaf` at (10, 10), shown at `w` x `h`.
fn shown(boolean: NodeRecord, leaf: ConstraintAxis, w: f32, h: f32) -> Boxes {
    let mut comp = make_frame("comp", 0.0, 0.0, 40.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    layout_expanded(&make_doc(
        vec!["inst"],
        vec![
            instance_of_comp(0.0, 0.0, w, h),
            comp,
            boolean,
            stated(make_rect("leaf", 10.0, 10.0, 20.0, 20.0), leaf, leaf),
        ],
    ))
}

fn ring() -> NodeRecord {
    let at = [0.0, 0.0, 40.0, 40.0];
    container("bool", NodeKind::BooleanOperation, at, vec!["leaf"])
}

#[test]
fn shapes_scale_with_a_resized_boolean_whatever_they_state() {
    use ConstraintAxis::{Center, Max, Min, Scale, Stretch};
    for own in [Scale, Stretch] {
        for leaf in [Min, Center, Max, Stretch, Scale] {
            let map = shown(stated(ring(), own, own), leaf, 160.0, 80.0);
            assert_box(&map, "inst/bool", (0.0, 0.0, 160.0, 80.0));
            assert_box(&map, "inst/bool/leaf", (40.0, 20.0, 80.0, 40.0));
        }
    }
}

#[test]
fn a_boolean_scales_only_on_the_axis_that_is_resized() {
    let ring = stated(ring(), ConstraintAxis::Scale, ConstraintAxis::Min);
    let map = shown(ring, ConstraintAxis::Min, 160.0, 160.0);
    assert_box(&map, "inst/bool", (0.0, 0.0, 160.0, 40.0));
    assert_box(&map, "inst/bool/leaf", (40.0, 10.0, 80.0, 20.0));
}

#[test]
fn a_pinned_boolean_keeps_its_shapes() {
    use ConstraintAxis::{Center, Max, Min};
    for (own, at) in [(Min, 0.0), (Center, 60.0), (Max, 120.0)] {
        let map = shown(stated(ring(), own, own), Min, 160.0, 160.0);
        assert_box(&map, "inst/bool", (at, at, 40.0, 40.0));
        assert_box(&map, "inst/bool/leaf", (at + 10.0, at + 10.0, 20.0, 20.0));
    }
}

#[test]
fn nested_booleans_and_groups_scale_down_to_their_shapes() {
    let mut comp = make_frame("comp", 0.0, 0.0, 40.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    let scale = ConstraintAxis::Scale;
    let outer = container(
        "bool",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        vec!["grp"],
    );
    let map = layout_expanded(&make_doc(
        vec!["inst"],
        vec![
            instance_of_comp(0.0, 0.0, 80.0, 120.0),
            comp,
            stated(outer, scale, scale),
            container("grp", NodeKind::Group, [4.0, 4.0, 32.0, 32.0], vec!["in"]),
            container(
                "in",
                NodeKind::BooleanOperation,
                [2.0, 2.0, 20.0, 20.0],
                vec!["leaf"],
            ),
            make_rect("leaf", 5.0, 5.0, 10.0, 10.0),
        ],
    ));
    assert_box(&map, "inst/bool/grp", (8.0, 12.0, 64.0, 96.0));
    assert_box(&map, "inst/bool/grp/in", (12.0, 18.0, 40.0, 60.0));
    assert_box(&map, "inst/bool/grp/in/leaf", (22.0, 33.0, 20.0, 30.0));
}

#[test]
fn a_group_outside_a_boolean_still_follows_the_constraints_of_its_children() {
    let row = AutoLayout {
        mode: LayoutMode::Horizontal,
        ..AutoLayout::default()
    };
    let mut root = make_frame("root", 0.0, 0.0, 200.0, 40.0, vec!["grp"]);
    root.auto_layout = Some(row);
    let mut group = container("grp", NodeKind::Group, [0.0, 0.0, 40.0, 40.0], vec!["leaf"]);
    group.layout_sizing_h = SizingMode::Fill;
    let leaf = make_rect("leaf", 10.0, 10.0, 20.0, 20.0);
    let map = layout_plain(vec![root, group, leaf]);
    assert_box(&map, "grp", (0.0, 0.0, 200.0, 40.0));
    assert_box(&map, "leaf", (10.0, 10.0, 20.0, 20.0));
}

#[test]
fn a_boolean_that_fills_an_auto_layout_scales_its_shapes() {
    let mut root = make_frame("root", 0.0, 0.0, 200.0, 40.0, vec!["bool"]);
    root.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        ..AutoLayout::default()
    });
    // Without a width of its own, as `w=fill` leaves it, the boolean starts from the 30 its shape reaches.
    for (own, x, w) in [(40.0, 50.0, 100.0), (0.0, 200.0 / 3.0, 400.0 / 3.0)] {
        let mut filling = ring();
        filling.width = own;
        filling.layout_sizing_h = SizingMode::Fill;
        let leaf = make_rect("leaf", 10.0, 10.0, 20.0, 20.0);
        let map = layout_plain(vec![root.clone(), filling, leaf]);
        assert_box(&map, "bool", (0.0, 0.0, 200.0, 40.0));
        assert_box(&map, "leaf", (x, 10.0, w, 20.0));
    }
}

#[test]
fn a_boolean_without_a_size_keeps_its_shapes() {
    let mut root = ring();
    root.id = NodeId::new("root");
    (root.width, root.height) = (0.0, 0.0);
    let map = layout_plain(vec![root, make_rect("leaf", 10.0, 10.0, 20.0, 20.0)]);
    assert_box(&map, "leaf", (10.0, 10.0, 20.0, 20.0));
}

#[test]
fn an_edit_that_resizes_a_boolean_invalidates_its_shapes_only() {
    let mut root = make_frame("root", 0.0, 0.0, 200.0, 40.0, vec!["bool", "grp"]);
    root.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        ..AutoLayout::default()
    });
    let at = [0.0, 0.0, 40.0, 40.0];
    let mut filling = ring();
    filling.layout_sizing_h = SizingMode::Fill;
    let group = container("grp", NodeKind::Group, at, vec!["free"]);
    let mut nodes = vec![
        root,
        filling,
        group,
        make_rect("leaf", 10.0, 10.0, 20.0, 20.0),
        make_rect("free", 10.0, 10.0, 20.0, 20.0),
    ];
    for (child, parent) in [(1, "root"), (2, "root"), (3, "bool"), (4, "grp")] {
        nodes[child].parent = Some(NodeId::new(parent));
    }
    let mut doc = make_doc(vec!["root"], nodes);
    let preserved = PreservedFigData {
        baseline_node_digests: compute_baseline_digests(&doc).nodes,
        ..PreservedFigData::default()
    };
    doc.preserved = Some(preserved.into());
    let root = doc.nodes.get_mut(&NodeId::new("root")).expect("root");
    root.width = 300.0;
    let found = compute_invalidation_closure(&doc, None, None).invalidated_nodes;
    let has = |id: &str| found.contains(&NodeId::new(id));
    assert!(has("bool") && has("leaf"), "{found:?}");
    assert!(has("grp") && !has("free"), "{found:?}");
}

#[test]
fn a_quarter_turn_swaps_the_axes_of_an_operand() {
    let scale = ConstraintAxis::Scale;
    let mut comp = make_frame("comp", 0.0, 0.0, 40.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    let mut leaf = make_rect("leaf", 10.0, 15.0, 20.0, 10.0);
    leaf.rotation = 90.0;
    let map = layout_expanded(&make_doc(
        vec!["inst"],
        vec![
            instance_of_comp(0.0, 0.0, 160.0, 40.0),
            comp,
            stated(ring(), scale, scale),
            leaf,
        ],
    ));
    // Around the middle at (80, 20) it covers 40x20 of the boolean.
    assert_box(&map, "inst/bool/leaf", (70.0, 0.0, 20.0, 40.0));
}

#[test]
fn a_nested_boolean_without_a_size_passes_the_scale_on() {
    let scale = ConstraintAxis::Scale;
    let mut comp = make_frame("comp", 0.0, 0.0, 40.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    let at = [0.0, 0.0, 40.0, 40.0];
    let outer = container("bool", NodeKind::BooleanOperation, at, vec!["in"]);
    let at = [5.0, 5.0, 0.0, 0.0];
    let map = layout_expanded(&make_doc(
        vec!["inst"],
        vec![
            instance_of_comp(0.0, 0.0, 80.0, 120.0),
            comp,
            stated(outer, scale, scale),
            container("in", NodeKind::BooleanOperation, at, vec!["leaf"]),
            make_rect("leaf", 2.0, 2.0, 20.0, 20.0),
        ],
    ));
    assert_box(&map, "inst/bool/in/leaf", (14.0, 21.0, 40.0, 60.0));
}

#[test]
fn a_size_override_and_a_size_limit_scale_the_shapes() {
    let mut comp = make_frame("comp", 0.0, 0.0, 40.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    let mut inst = instance_of_comp(0.0, 0.0, 40.0, 40.0);
    inst.instance_overrides = vec![InstanceOverride {
        target_path: "bool".to_owned(),
        value: OverrideValue::Size {
            width: 80.0,
            height: 40.0,
        },
    }];
    let leaf = make_rect("leaf", 10.0, 10.0, 20.0, 20.0);
    let map = layout_expanded(&make_doc(vec!["inst"], vec![inst, comp, ring(), leaf]));
    assert_box(&map, "inst/bool/leaf", (20.0, 10.0, 40.0, 20.0));

    let mut limited = ring();
    limited.min_width = Some(80.0);
    limited.max_height = Some(20.0);
    let map = shown(limited, ConstraintAxis::Min, 40.0, 40.0);
    assert_box(&map, "inst/bool/leaf", (20.0, 5.0, 40.0, 10.0));
}

/// What an edit of the boolean itself invalidates in a document that was imported.
fn invalidated_by_an_edit(boolean: NodeRecord, overrides: Vec<InstanceOverride>) -> Vec<String> {
    let mut comp = make_frame("comp", 0.0, 0.0, 40.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    let mut boolean = boolean;
    boolean.parent = Some(NodeId::new("comp"));
    let mut leaf = make_rect("leaf", 10.0, 10.0, 20.0, 20.0);
    leaf.parent = Some(NodeId::new("bool"));
    let mut inst = instance_of_comp(0.0, 0.0, 40.0, 40.0);
    inst.instance_overrides = overrides;
    let mut doc = make_doc(vec!["comp", "inst"], vec![inst, comp, boolean, leaf]);
    let preserved = PreservedFigData {
        baseline_node_digests: compute_baseline_digests(&doc).nodes,
        ..PreservedFigData::default()
    };
    doc.preserved = Some(preserved.into());
    let edited = doc.nodes.get_mut(&NodeId::new("bool")).expect("boolean");
    edited.width = 50.0;
    let found = compute_invalidation_closure(&doc, None, None).invalidated_nodes;
    found.iter().map(|id| id.as_str().to_owned()).collect()
}

#[test]
fn every_way_to_resize_a_boolean_invalidates_its_shapes() {
    let has_leaf = |found: Vec<String>| found.iter().any(|id| id == "leaf");
    let limits: [fn(&mut NodeRecord); 4] = [
        |node| node.min_width = Some(80.0),
        |node| node.max_width = Some(20.0),
        |node| node.min_height = Some(80.0),
        |node| node.max_height = Some(20.0),
    ];
    for limit in limits {
        let mut limited = ring();
        limit(&mut limited);
        assert!(has_leaf(invalidated_by_an_edit(limited, Vec::new())));
    }
    let size = InstanceOverride {
        target_path: "bool".to_owned(),
        value: OverrideValue::Size {
            width: 80.0,
            height: 40.0,
        },
    };
    assert!(has_leaf(invalidated_by_an_edit(ring(), vec![size])));
    assert!(!has_leaf(invalidated_by_an_edit(ring(), Vec::new())));
}
