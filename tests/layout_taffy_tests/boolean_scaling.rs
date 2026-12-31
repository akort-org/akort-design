//! The shapes of a boolean scale with it whatever they state, as nothing outside the boolean can see them.

use std::collections::BTreeMap;

use akort_design::engine::{build_prepared_render_data, compute_invalidation_closure};
use akort_design::ir::{
    AkDesignDocument, AutoLayout, ConstraintAxis, Constraints, InstanceOverride, LayoutMode,
    NodeId, NodeKind, NodeRecord, OverrideValue, PreservedFigData, ResolvedView, SizingMode,
    ThemeOverlay, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::layout::TaffyLayoutEngine;
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::scene::{expand_scene, expand_scene_with_limits};
use akort_design::split_io::compute_baseline_digests;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::LayoutEngine;
use akort_design::variables::resolve::resolve_view_bindings_with_diagnostics;
use akort_design::variables::resolve_view_bindings;

use crate::common::{MockTextShaper, make_doc, make_frame, make_rect};
use crate::figma_flex_rules::{
    Boxes, assert_box, instance_of_comp, layout_expanded, layout_plain, occ,
};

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

fn size_collection(entries: &[(&str, f32, f32)]) -> VariableCollection {
    let mut variables = BTreeMap::new();
    for &(name, compact, wide) in entries {
        variables.insert(
            name.to_owned(),
            VariableDef {
                name: name.to_owned(),
                var_type: VariableType::Float,
                values_by_mode: BTreeMap::from([
                    ("compact".to_owned(), VariableValue::Float(compact)),
                    ("wide".to_owned(), VariableValue::Float(wide)),
                ]),
                ..Default::default()
            },
        );
    }
    VariableCollection {
        name: "size".to_owned(),
        modes: vec![
            VariableMode {
                id: "compact".to_owned(),
                name: "Compact".to_owned(),
            },
            VariableMode {
                id: "wide".to_owned(),
                name: "Wide".to_owned(),
            },
        ],
        default_mode: "compact".to_owned(),
        variables,
    }
}

fn layout_with_bindings(doc: &AkDesignDocument, overlay: Option<&ThemeOverlay>) -> Boxes {
    let page = NodeId::new("page-1");
    let instances = expand_scene(doc, &page).expect("expand scene succeeds");
    let (tokens, bindings) =
        resolve_view_bindings(doc, &instances, overlay).expect("resolve bindings succeeds");
    let resolved = ResolvedView {
        active_modes: tokens.active_modes.clone(),
        tokens,
        bindings,
        instances,
        ..Default::default()
    };
    TaffyLayoutEngine
        .compute_layout(doc, &page, &resolved, &MockTextShaper)
        .expect("layout succeeds")
}

#[test]
fn a_size_override_on_a_bound_boolean_scales_from_its_authored_binding_per_mode() {
    let mut comp = make_frame("comp", 0.0, 0.0, 80.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    let mut boolean = container(
        "bool",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 0.0, 40.0],
        vec!["leaf"],
    );
    boolean
        .variable_bindings
        .fields
        .insert("width".to_owned(), "$size.nominal".to_owned());
    let mut inst = instance_of_comp(0.0, 0.0, 100.0, 40.0);
    inst.instance_overrides = vec![InstanceOverride {
        target_path: "bool".to_owned(),
        value: OverrideValue::Size {
            width: 100.0,
            height: 40.0,
        },
    }];
    let leaf = make_rect("leaf", 0.0, 0.0, 40.0, 20.0);
    let mut doc = make_doc(vec!["inst"], vec![inst, comp, boolean, leaf]);
    doc.collections.insert(
        "size".to_owned(),
        size_collection(&[("nominal", 80.0, 160.0), ("nominal_h", 80.0, 100.0)]),
    );

    let default_map = layout_with_bindings(&doc, None);
    assert_box(&default_map, "inst/bool", (0.0, 0.0, 100.0, 40.0));
    assert_box(&default_map, "inst/bool/leaf", (0.0, 0.0, 50.0, 20.0));

    let wide = ThemeOverlay {
        active_modes: BTreeMap::from([("size".to_owned(), "wide".to_owned())]),
        ..Default::default()
    };
    let wide_map = layout_with_bindings(&doc, Some(&wide));
    assert_box(&wide_map, "inst/bool/leaf", (0.0, 0.0, 25.0, 20.0));

    let token_overridden = ThemeOverlay {
        token_overrides: BTreeMap::from([("size.nominal".to_owned(), VariableValue::Float(200.0))]),
        ..Default::default()
    };
    let overridden_map = layout_with_bindings(&doc, Some(&token_overridden));
    assert_box(&overridden_map, "inst/bool/leaf", (0.0, 0.0, 20.0, 20.0));

    let mut pinned = doc.clone();
    pinned
        .nodes
        .get_mut(&NodeId::new("inst"))
        .expect("inst")
        .pinned_modes
        .insert("size".to_owned(), "wide".to_owned());
    let pinned_map = layout_with_bindings(&pinned, None);
    assert_box(&pinned_map, "inst/bool/leaf", (0.0, 0.0, 25.0, 20.0));

    let mut vertical = doc.clone();
    let vbool = vertical.nodes.get_mut(&NodeId::new("bool")).expect("bool");
    (vbool.width, vbool.height) = (40.0, 0.0);
    vbool.variable_bindings.fields.clear();
    vbool
        .variable_bindings
        .fields
        .insert("height".to_owned(), "$size.nominal_h".to_owned());
    vertical
        .nodes
        .get_mut(&NodeId::new("inst"))
        .expect("inst")
        .instance_overrides = vec![InstanceOverride {
        target_path: "bool".to_owned(),
        value: OverrideValue::Size {
            width: 80.0,
            height: 100.0,
        },
    }];
    let v_default = layout_with_bindings(&vertical, None);
    assert_box(&v_default, "inst/bool/leaf", (0.0, 0.0, 80.0, 25.0));
    let v_wide = layout_with_bindings(&vertical, Some(&wide));
    assert_box(&v_wide, "inst/bool/leaf", (0.0, 0.0, 80.0, 20.0));

    let mut both = doc.clone();
    let bbool = both.nodes.get_mut(&NodeId::new("bool")).expect("bool");
    (bbool.width, bbool.height) = (0.0, 0.0);
    bbool.variable_bindings.fields.clear();
    bbool
        .variable_bindings
        .fields
        .insert("size".to_owned(), "$size.nominal".to_owned());
    both.nodes
        .get_mut(&NodeId::new("inst"))
        .expect("inst")
        .instance_overrides = vec![InstanceOverride {
        target_path: "bool".to_owned(),
        value: OverrideValue::Size {
            width: 100.0,
            height: 120.0,
        },
    }];
    let both_map = layout_with_bindings(&both, None);
    assert_box(&both_map, "inst/bool/leaf", (0.0, 0.0, 50.0, 30.0));

    // Unknown named refs fail resolution; dangling wire GUIDs report a diagnostic and fall back to extent.
    let mut missing = doc.clone();
    missing
        .nodes
        .get_mut(&NodeId::new("bool"))
        .expect("bool")
        .variable_bindings
        .fields
        .insert("width".to_owned(), "$size.missing".to_owned());
    let page = NodeId::new("page-1");
    let missing_instances = expand_scene(&missing, &page).expect("expand missing");
    assert!(resolve_view_bindings(&missing, &missing_instances, None).is_err());

    let mut dangling = doc;
    dangling
        .nodes
        .get_mut(&NodeId::new("bool"))
        .expect("bool")
        .variable_bindings
        .fields
        .insert("width".to_owned(), "$99:1".to_owned());
    let dangling_instances = expand_scene(&dangling, &page).expect("expand dangling");
    let (tokens, bindings, diagnostics) =
        resolve_view_bindings_with_diagnostics(&dangling, &dangling_instances, None)
            .expect("dangling guid reports diagnostic");
    assert!(
        diagnostics
            .iter()
            .any(|diag| diag.code == "UnresolvedVariableBinding"),
        "{diagnostics:?}"
    );
    let dangling_view = ResolvedView {
        active_modes: tokens.active_modes.clone(),
        tokens,
        bindings,
        instances: dangling_instances,
        ..Default::default()
    };
    let dangling_map = TaffyLayoutEngine
        .compute_layout(&dangling, &page, &dangling_view, &MockTextShaper)
        .expect("layout dangling");
    assert_box(&dangling_map, "inst/bool/leaf", (0.0, 0.0, 100.0, 20.0));
}

#[test]
fn five_thousand_overridden_bound_booleans_lay_out_without_quadratic_blowup() {
    // N = 5,000 instances overriding a bound boolean would do O(N^2) work if reference_size rebuilt doc maps per occurrence.
    const COUNT: usize = 5_000;
    let mut comp = make_frame("comp", 0.0, 0.0, 80.0, 40.0, vec!["bool"]);
    comp.kind = NodeKind::Component;
    let mut boolean = container(
        "bool",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 0.0, 40.0],
        vec!["leaf"],
    );
    boolean
        .variable_bindings
        .fields
        .insert("width".to_owned(), "$size.nominal".to_owned());
    let leaf = make_rect("leaf", 0.0, 0.0, 40.0, 20.0);

    let mut roots = Vec::with_capacity(COUNT);
    let mut nodes = Vec::with_capacity(COUNT + 3);
    nodes.push(comp);
    nodes.push(boolean);
    nodes.push(leaf);
    for i in 0..COUNT {
        let id = format!("inst_{i}");
        roots.push(id.clone());
        let mut inst = instance_of_comp(0.0, (i as f32) * 40.0, 100.0, 40.0);
        inst.id = NodeId::new(&id);
        inst.instance_overrides = vec![InstanceOverride {
            target_path: "bool".to_owned(),
            value: OverrideValue::Size {
                width: 100.0,
                height: 40.0,
            },
        }];
        nodes.push(inst);
    }
    let root_refs: Vec<&str> = roots.iter().map(String::as_str).collect();
    let mut doc = make_doc(root_refs, nodes);
    doc.collections.insert(
        "size".to_owned(),
        size_collection(&[("nominal", 80.0, 160.0)]),
    );

    let started = std::time::Instant::now();
    let page = NodeId::new("page-1");
    let limits = DesignLimits::large_file();
    let instances = expand_scene_with_limits(&doc, &page, &limits).expect("expand scene succeeds");
    let (tokens, bindings) =
        resolve_view_bindings(&doc, &instances, None).expect("resolve bindings succeeds");
    let resolved = ResolvedView {
        active_modes: tokens.active_modes.clone(),
        tokens,
        bindings,
        instances,
        ..Default::default()
    };
    let map = TaffyLayoutEngine
        .compute_layout_with_limits(&doc, &page, &resolved, &MockTextShaper, &limits)
        .expect("layout succeeds");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(30),
        "5,000 overridden bound booleans took {elapsed:?}"
    );
    assert_box(&map, "inst_0/bool/leaf", (0.0, 0.0, 50.0, 20.0));
    assert_box(
        &map,
        &format!("inst_{}/bool/leaf", COUNT - 1),
        (0.0, ((COUNT - 1) as f32) * 40.0, 50.0, 20.0),
    );
}

#[test]
fn changing_a_min_or_max_size_token_invalidates_boolean_operands() {
    for key in [
        "min_width",
        "minWidth",
        "MIN_WIDTH",
        "max_width",
        "min_height",
        "max_height",
        "size",
    ] {
        let mut boolean = container(
            "bool",
            NodeKind::BooleanOperation,
            [0.0, 0.0, 40.0, 40.0],
            vec!["grp"],
        );
        boolean
            .variable_bindings
            .fields
            .insert(key.to_owned(), "$size.limit".to_owned());
        let mut grp = container("grp", NodeKind::Group, [0.0, 0.0, 40.0, 40.0], vec!["leaf"]);
        grp.parent = Some(NodeId::new("bool"));
        let mut leaf = make_rect("leaf", 10.0, 10.0, 20.0, 20.0);
        leaf.parent = Some(NodeId::new("grp"));
        let mut doc = make_doc(vec!["bool"], vec![boolean, grp, leaf]);
        doc.collections
            .insert("size".to_owned(), size_collection(&[("limit", 40.0, 80.0)]));
        let digests = compute_baseline_digests(&doc);
        doc.preserved = Some(
            PreservedFigData {
                baseline_node_digests: digests.nodes,
                baseline_collection_digests: digests.collections,
                baseline_variable_digests: digests.variables,
                ..PreservedFigData::default()
            }
            .into(),
        );
        let var = doc
            .collections
            .get_mut("size")
            .and_then(|c| c.variables.get_mut("limit"))
            .expect("limit");
        var.values_by_mode
            .insert("compact".to_owned(), VariableValue::Float(80.0));

        let found = compute_invalidation_closure(&doc, None, None).invalidated_nodes;
        assert!(
            found.contains(&NodeId::new("bool"))
                && found.contains(&NodeId::new("grp"))
                && found.contains(&NodeId::new("leaf")),
            "{key}: {found:?}"
        );
    }
}

#[test]
fn editing_an_instance_size_override_populates_boolean_and_group_operands_only() {
    let mut comp = make_frame("comp", 0.0, 0.0, 40.0, 40.0, vec!["comp_ring"]);
    comp.kind = NodeKind::Component;
    let mut comp_ring = container(
        "comp_ring",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        vec!["comp_leaf"],
    );
    comp_ring.parent = Some(NodeId::new("comp"));
    let mut comp_leaf = make_rect("comp_leaf", 10.0, 10.0, 20.0, 20.0);
    comp_leaf.parent = Some(NodeId::new("comp_ring"));

    let mut ring_node = container(
        "ring",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        vec!["leaf", "grp"],
    );
    ring_node.parent = Some(NodeId::new("inst"));
    let mut leaf = make_rect("leaf", 10.0, 10.0, 20.0, 20.0);
    leaf.parent = Some(NodeId::new("ring"));
    let mut grp = container(
        "grp",
        NodeKind::Group,
        [0.0, 0.0, 40.0, 40.0],
        vec!["nested"],
    );
    grp.parent = Some(NodeId::new("ring"));
    let mut nested = make_rect("nested", 5.0, 5.0, 10.0, 10.0);
    nested.parent = Some(NodeId::new("grp"));
    let mut inner_box = make_frame("box", 0.0, 0.0, 40.0, 40.0, vec!["unrelated"]);
    inner_box.parent = Some(NodeId::new("inst"));
    let mut unrelated = make_rect("unrelated", 2.0, 2.0, 8.0, 8.0);
    unrelated.parent = Some(NodeId::new("box"));

    let mut inst = instance_of_comp(0.0, 0.0, 40.0, 40.0);
    inst.children = vec![NodeId::new("ring"), NodeId::new("box")];
    let mut inst2 = instance_of_comp(100.0, 0.0, 40.0, 40.0);
    inst2.id = NodeId::new("inst2");
    let mut inst2_ring = container(
        "ring2",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        vec!["leaf2"],
    );
    inst2_ring.parent = Some(NodeId::new("inst2"));
    let mut leaf2 = make_rect("leaf2", 10.0, 10.0, 20.0, 20.0);
    leaf2.parent = Some(NodeId::new("ring2"));
    inst2.children = vec![NodeId::new("ring2")];
    let other_bool = container(
        "other_bool",
        NodeKind::BooleanOperation,
        [200.0, 0.0, 40.0, 40.0],
        vec!["other_leaf"],
    );
    let mut other_leaf = make_rect("other_leaf", 10.0, 10.0, 20.0, 20.0);
    other_leaf.parent = Some(NodeId::new("other_bool"));

    let mut doc = make_doc(
        vec!["comp", "inst", "inst2", "other_bool"],
        vec![
            comp, comp_ring, comp_leaf, ring_node, leaf, grp, nested, inner_box, unrelated, inst,
            inst2, inst2_ring, leaf2, other_bool, other_leaf,
        ],
    );
    let digests = compute_baseline_digests(&doc);
    doc.preserved = Some(
        PreservedFigData {
            baseline_node_digests: digests.nodes,
            ..PreservedFigData::default()
        }
        .into(),
    );

    let edited_inst = doc.nodes.get_mut(&NodeId::new("inst")).expect("inst");
    edited_inst.instance_overrides = vec![InstanceOverride {
        target_path: "comp_ring".to_owned(),
        value: OverrideValue::Size {
            width: 80.0,
            height: 40.0,
        },
    }];

    let invalidation = compute_invalidation_closure(&doc, None, None);
    assert!(
        !invalidation
            .invalidated_nodes
            .contains(&NodeId::new("leaf"))
    );
    assert!(
        !invalidation
            .invalidated_nodes
            .contains(&NodeId::new("nested"))
    );
    assert!(
        !invalidation
            .invalidated_nodes
            .contains(&NodeId::new("comp_leaf"))
    );

    let page = NodeId::new("page-1");
    let instances = expand_scene(&doc, &page).expect("expand");
    let mut resolved = ResolvedView {
        instances,
        ..Default::default()
    };
    resolved.layout = TaffyLayoutEngine
        .compute_layout(&doc, &page, &resolved, &MockTextShaper)
        .expect("layout");
    let shaper = CosmicTextShaper::new();
    let budget = RequestMemoryBudget::default();
    let prepared = build_prepared_render_data(&doc, &resolved, &invalidation, &shaper, &budget)
        .expect("prepare")
        .expect("dirty prepared data");

    assert!(
        prepared
            .geometries
            .contains_key(&occ("inst/comp_ring/comp_leaf"))
    );
    assert_eq!(
        prepared.geometries[&occ("inst/comp_ring/comp_leaf")]
            .layout
            .width,
        40.0
    );
    assert!(prepared.geometries.contains_key(&occ("inst/ring/leaf")));
    assert!(
        prepared
            .geometries
            .contains_key(&occ("inst/ring/grp/nested"))
    );
    assert!(!prepared.geometries.contains_key(&occ("inst/box/unrelated")));
    assert!(
        !prepared
            .geometries
            .contains_key(&occ("inst2/comp_ring/comp_leaf"))
    );
    assert!(!prepared.geometries.contains_key(&occ("inst2/ring2/leaf2")));
    assert!(!prepared.geometries.contains_key(&occ("comp_leaf")));
    assert!(!prepared.geometries.contains_key(&occ("other_bool")));
    assert!(!prepared.geometries.contains_key(&occ("other_leaf")));
}

#[test]
fn an_unrelated_edit_leaves_an_imported_boolean_untouched() {
    let other_bool = container(
        "other_bool",
        NodeKind::BooleanOperation,
        [0.0, 0.0, 40.0, 40.0],
        vec!["other_leaf"],
    );
    let mut other_leaf = make_rect("other_leaf", 10.0, 10.0, 20.0, 20.0);
    other_leaf.parent = Some(NodeId::new("other_bool"));
    let sibling = make_rect("sibling", 100.0, 0.0, 20.0, 20.0);
    let mut doc = make_doc(
        vec!["other_bool", "sibling"],
        vec![other_bool, other_leaf, sibling],
    );
    let digests = compute_baseline_digests(&doc);
    doc.preserved = Some(
        PreservedFigData {
            baseline_node_digests: digests.nodes,
            ..PreservedFigData::default()
        }
        .into(),
    );

    doc.nodes
        .get_mut(&NodeId::new("sibling"))
        .expect("sibling")
        .width = 60.0;

    let invalidation = compute_invalidation_closure(&doc, None, None);
    assert!(
        !invalidation
            .invalidated_nodes
            .contains(&NodeId::new("other_bool"))
    );
    assert!(
        !invalidation
            .invalidated_nodes
            .contains(&NodeId::new("other_leaf"))
    );

    let page = NodeId::new("page-1");
    let instances = expand_scene(&doc, &page).expect("expand");
    let mut resolved = ResolvedView {
        instances,
        ..Default::default()
    };
    resolved.layout = TaffyLayoutEngine
        .compute_layout(&doc, &page, &resolved, &MockTextShaper)
        .expect("layout");
    let shaper = CosmicTextShaper::new();
    let budget = RequestMemoryBudget::default();
    let prepared = build_prepared_render_data(&doc, &resolved, &invalidation, &shaper, &budget)
        .expect("prepare")
        .expect("dirty prepared data");
    assert!(!prepared.geometries.contains_key(&occ("other_bool")));
    assert!(!prepared.geometries.contains_key(&occ("other_leaf")));
    assert!(prepared.geometries.contains_key(&occ("sibling")));
}
