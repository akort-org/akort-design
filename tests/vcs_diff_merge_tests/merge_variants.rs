use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, InstanceOverride, NodeId, NodeKind, OverrideValue, PropertyValue,
};
use akort_design::vcs::{merge_scenes, validate_document_invariants};

use crate::common::{make_node, sample_base_document};

#[test]
fn validate_invariants_rejects_dangling_instance_overrides() {
    let mut doc = sample_base_document();

    let mut comp = make_node(
        "btn-comp",
        Some("components.button"),
        NodeKind::Component,
        "Button",
        None,
        120.0,
        40.0,
    );
    comp.order_key = "b0".to_owned();
    comp.children = vec![NodeId::new("btn-label")];

    let mut comp_label = make_node(
        "btn-label",
        Some("label"),
        NodeKind::Text,
        "Label",
        Some("btn-comp"),
        80.0,
        20.0,
    );
    comp_label.order_key = "a0".to_owned();

    let mut inst = make_node(
        "btn-inst",
        Some("dashboard.btn-inst"),
        NodeKind::Instance,
        "Primary Button",
        Some("body"),
        120.0,
        40.0,
    );
    inst.order_key = "a0".to_owned();
    inst.component_id = Some(NodeId::new("btn-comp"));
    inst.instance_overrides = vec![InstanceOverride {
        target_path: "label".to_owned(),
        value: OverrideValue::Text("Save".to_owned()),
    }];

    doc.pages[0].root_children.push(comp.id.clone());
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(inst.id.clone());
    doc.nodes.insert(comp.id.clone(), comp);
    doc.nodes.insert(comp_label.id.clone(), comp_label);
    doc.nodes.insert(inst.id.clone(), inst);
    validate_document_invariants(&doc).expect("valid override target by source_id must pass");

    doc.nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .instance_overrides[0]
        .target_path = "btn-label".to_owned();
    validate_document_invariants(&doc).expect("valid override target by node id must pass");

    let mut bad_target = doc.clone();
    bad_target
        .nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .instance_overrides[0]
        .target_path = "missing/descendant".to_owned();
    assert!(matches!(
        validate_document_invariants(&bad_target),
        Err(DesignError::Validation(_))
    ));

    let mut non_instance_override = sample_base_document();
    non_instance_override
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .instance_overrides
        .push(InstanceOverride {
            target_path: "header".to_owned(),
            value: OverrideValue::Visible(false),
        });
    assert!(matches!(
        validate_document_invariants(&non_instance_override),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_component_instancing_cycles() {
    // 1. Direct self-instancing: Comp A -> Instance(Comp A).
    let mut self_cycle = sample_base_document();
    let mut comp_a = make_node(
        "comp-a",
        Some("components.a"),
        NodeKind::Component,
        "Comp A",
        None,
        100.0,
        100.0,
    );
    comp_a.order_key = "b0".to_owned();
    comp_a.children = vec![NodeId::new("inst-a")];
    let mut inst_a = make_node(
        "inst-a",
        Some("components.a.self"),
        NodeKind::Instance,
        "Self Inst",
        Some("comp-a"),
        50.0,
        50.0,
    );
    inst_a.order_key = "a0".to_owned();
    inst_a.component_id = Some(NodeId::new("comp-a"));
    self_cycle.pages[0].root_children.push(comp_a.id.clone());
    self_cycle.nodes.insert(comp_a.id.clone(), comp_a);
    self_cycle.nodes.insert(inst_a.id.clone(), inst_a);
    assert!(matches!(
        validate_document_invariants(&self_cycle),
        Err(DesignError::Validation(_))
    ));

    // 2. Indirect nested cycle: Comp A -> Wrapper Frame -> Instance(Comp B), Comp B -> Instance(Comp A).
    let mut mutual_cycle = sample_base_document();
    let mut comp_a = make_node(
        "comp-a",
        Some("components.a"),
        NodeKind::Component,
        "Comp A",
        None,
        100.0,
        100.0,
    );
    comp_a.order_key = "b0".to_owned();
    comp_a.children = vec![NodeId::new("wrap-a")];

    let mut wrap_a = make_node(
        "wrap-a",
        Some("components.a.wrap"),
        NodeKind::Frame,
        "Wrap A",
        Some("comp-a"),
        80.0,
        80.0,
    );
    wrap_a.order_key = "a0".to_owned();
    wrap_a.children = vec![NodeId::new("inst-b")];

    let mut inst_b = make_node(
        "inst-b",
        Some("components.a.inst-b"),
        NodeKind::Instance,
        "Inst B",
        Some("wrap-a"),
        60.0,
        60.0,
    );
    inst_b.order_key = "a0".to_owned();
    inst_b.component_id = Some(NodeId::new("comp-b"));

    let mut comp_b = make_node(
        "comp-b",
        Some("components.b"),
        NodeKind::Component,
        "Comp B",
        None,
        100.0,
        100.0,
    );
    comp_b.order_key = "b1".to_owned();
    comp_b.children = vec![NodeId::new("inst-back-a")];

    let mut inst_back_a = make_node(
        "inst-back-a",
        Some("components.b.inst-a"),
        NodeKind::Instance,
        "Inst A",
        Some("comp-b"),
        40.0,
        40.0,
    );
    inst_back_a.order_key = "a0".to_owned();
    inst_back_a.component_id = Some(NodeId::new("comp-a"));

    mutual_cycle.pages[0].root_children.push(comp_a.id.clone());
    mutual_cycle.pages[0].root_children.push(comp_b.id.clone());
    for node in [comp_a, wrap_a, inst_b, comp_b, inst_back_a] {
        mutual_cycle.nodes.insert(node.id.clone(), node);
    }
    assert!(matches!(
        validate_document_invariants(&mutual_cycle),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_component_set_variants_and_display_name_overrides() {
    let mut doc = sample_base_document();

    // ComponentSet with Parent variant instantiating Leaf variant must NOT report a false cycle.
    let mut tree_set = make_node(
        "tree-set",
        Some("components.tree-set"),
        NodeKind::ComponentSet,
        "TreeItem",
        None,
        200.0,
        40.0,
    );
    tree_set.order_key = "b0".to_owned();
    tree_set.children = vec![NodeId::new("tree-parent"), NodeId::new("tree-leaf")];

    let mut var_parent = make_node(
        "tree-parent",
        Some("components.tree-set.parent"),
        NodeKind::Component,
        "State=Parent",
        Some("tree-set"),
        200.0,
        40.0,
    );
    var_parent.order_key = "a0".to_owned();
    var_parent.children = vec![NodeId::new("nested-leaf-inst"), NodeId::new("parent-title")];

    let mut nested_leaf = make_node(
        "nested-leaf-inst",
        Some("cta"),
        NodeKind::Instance,
        "Nested Leaf",
        Some("tree-parent"),
        180.0,
        24.0,
    );
    nested_leaf.order_key = "a0".to_owned();
    nested_leaf.component_id = Some(NodeId::new("tree-set"));
    nested_leaf.instance_overrides = vec![InstanceOverride {
        target_path: "State".to_owned(),
        value: OverrideValue::Property(PropertyValue::from("Leaf")),
    }];

    let mut parent_title = make_node(
        "parent-title",
        Some("title-node"),
        NodeKind::Text,
        "Title",
        Some("tree-parent"),
        120.0,
        20.0,
    );
    parent_title.order_key = "a1".to_owned();

    let mut var_leaf = make_node(
        "tree-leaf",
        Some("components.tree-set.leaf"),
        NodeKind::Component,
        "State=Leaf",
        Some("tree-set"),
        180.0,
        24.0,
    );
    var_leaf.order_key = "a1".to_owned();
    var_leaf.children = vec![NodeId::new("leaf-glyph")];

    let mut leaf_glyph = make_node(
        "leaf-glyph",
        Some("glyph-id"),
        NodeKind::Icon,
        "Glyph",
        Some("tree-leaf"),
        16.0,
        16.0,
    );
    leaf_glyph.order_key = "a0".to_owned();

    // Instance selecting Parent variant with display-name overrides ("Title" and "cta/Glyph").
    let mut inst = make_node(
        "tree-inst",
        Some("dashboard.tree-inst"),
        NodeKind::Instance,
        "Tree Instance",
        Some("body"),
        200.0,
        40.0,
    );
    inst.order_key = "a0".to_owned();
    inst.component_id = Some(NodeId::new("tree-set"));
    inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "State".to_owned(),
            value: OverrideValue::Property(PropertyValue::from("Parent")),
        },
        InstanceOverride {
            target_path: "Title".to_owned(),
            value: OverrideValue::Text("Root Folder".to_owned()),
        },
        InstanceOverride {
            target_path: "cta/Glyph".to_owned(),
            value: OverrideValue::Icon("chevron-right".to_owned()),
        },
    ];

    doc.pages[0].root_children.push(tree_set.id.clone());
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(inst.id.clone());
    for node in [
        tree_set,
        var_parent,
        nested_leaf,
        parent_title,
        var_leaf,
        leaf_glyph,
        inst,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants(&doc)
        .expect("sibling variant selection and display-name overrides must pass");

    // Targeting a child that only exists in an unselected variant must fail.
    let mut wrong_variant_override = doc.clone();
    wrong_variant_override
        .nodes
        .get_mut(&NodeId::new("tree-inst"))
        .expect("tree-inst")
        .instance_overrides = vec![
        InstanceOverride {
            target_path: "State".to_owned(),
            value: OverrideValue::Property(PropertyValue::from("Leaf")),
        },
        InstanceOverride {
            target_path: "Title".to_owned(),
            value: OverrideValue::Text("Does Not Exist On Leaf".to_owned()),
        },
    ];
    assert!(matches!(
        validate_document_invariants(&wrong_variant_override),
        Err(DesignError::Validation(_))
    ));

    // Selecting Parent inside Parent creates a real variant cycle and must fail.
    let mut cyclic_variant = doc.clone();
    cyclic_variant
        .nodes
        .get_mut(&NodeId::new("nested-leaf-inst"))
        .expect("nested-leaf-inst")
        .instance_overrides = vec![InstanceOverride {
        target_path: "State".to_owned(),
        value: OverrideValue::Property(PropertyValue::from("Parent")),
    }];
    assert!(matches!(
        validate_document_invariants(&cyclic_variant),
        Err(DesignError::Validation(_))
    ));

    // Component-scoped override remapping during merge must NOT corrupt non-NodeId overrides.
    let base_m = doc.clone();
    let mut ours_m = base_m.clone();
    let mut theirs_m = base_m.clone();

    let mut ours_unrelated = make_node(
        "Title",
        Some("unrelated.title"),
        NodeKind::Rectangle,
        "Unrelated Sourced",
        Some("header"),
        20.0,
        20.0,
    );
    ours_unrelated.order_key = "a1".to_owned();
    ours_m
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(ours_unrelated.id.clone());
    ours_m
        .nodes
        .insert(ours_unrelated.id.clone(), ours_unrelated);

    let mut theirs_raw_title = make_node(
        "Title",
        None,
        NodeKind::Rectangle,
        "Unrelated Raw",
        Some("header"),
        30.0,
        20.0,
    );
    theirs_raw_title.order_key = "a2".to_owned();
    theirs_m
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(theirs_raw_title.id.clone());
    theirs_m
        .nodes
        .insert(theirs_raw_title.id.clone(), theirs_raw_title);

    let merged = merge_scenes(&base_m, &ours_m, &theirs_m)
        .expect("unrelated NodeId collision must not corrupt component override target_path");
    assert!(merged.conflicts.is_empty());
    let merged_inst = merged
        .document
        .nodes
        .get(&NodeId::new("tree-inst"))
        .expect("tree-inst");
    assert!(
        merged_inst
            .instance_overrides
            .iter()
            .any(|ov| ov.target_path == "Title")
    );
}

#[test]
fn merge_and_validate_reject_empty_component_set_referenced_by_plain_instance() {
    let mut base = sample_base_document();
    let mut btn_set = make_node(
        "btn-set",
        Some("components.btn-set"),
        NodeKind::ComponentSet,
        "Button",
        None,
        120.0,
        40.0,
    );
    btn_set.order_key = "b0".to_owned();
    btn_set.children = vec![NodeId::new("btn-default")];

    let mut btn_default = make_node(
        "btn-default",
        Some("components.btn-set.default"),
        NodeKind::Component,
        "State=Default",
        Some("btn-set"),
        120.0,
        40.0,
    );
    btn_default.order_key = "a0".to_owned();

    base.pages[0].root_children.push(btn_set.id.clone());
    base.nodes.insert(btn_set.id.clone(), btn_set);
    base.nodes.insert(btn_default.id.clone(), btn_default);
    validate_document_invariants(&base).expect("base with unused ComponentSet must be valid");

    let mut ours = base.clone();
    ours.nodes.remove(&NodeId::new("btn-default"));
    ours.nodes
        .get_mut(&NodeId::new("btn-set"))
        .expect("btn-set")
        .children
        .clear();
    validate_document_invariants(&ours).expect("unused empty ComponentSet has no instances");

    let mut theirs = base.clone();
    let mut plain_inst = make_node(
        "btn-inst",
        Some("dashboard.btn-inst"),
        NodeKind::Instance,
        "Plain Button Instance",
        Some("body"),
        120.0,
        40.0,
    );
    plain_inst.order_key = "a0".to_owned();
    plain_inst.component_id = Some(NodeId::new("btn-set"));
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(plain_inst.id.clone());
    theirs.nodes.insert(plain_inst.id.clone(), plain_inst);
    validate_document_invariants(&theirs).expect("branch with plain instance must be valid");

    let mut broken = theirs.clone();
    broken.nodes.remove(&NodeId::new("btn-default"));
    broken
        .nodes
        .get_mut(&NodeId::new("btn-set"))
        .expect("btn-set")
        .children
        .clear();
    assert!(
        matches!(
            validate_document_invariants(&broken),
            Err(DesignError::Validation(_))
        ),
        "override-free instance targeting an empty ComponentSet must fail validation"
    );

    let forward = merge_scenes(&base, &ours, &theirs)
        .expect("merge must resurrect variant and report conflict instead of invalid IR");
    assert!(
        forward
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:components.btn-set.default" && c.property == "existence"),
        "forward merge must record existence conflict for deleted ComponentSet variant"
    );
    validate_document_invariants(&forward.document).expect("forward candidate IR must be valid");
    akort_design::scene::expand_scene(&forward.document, &NodeId::new("page-1"))
        .expect("forward candidate IR must expand cleanly");

    let reverse = merge_scenes(&base, &theirs, &ours)
        .expect("symmetric merge must resurrect variant and report conflict");
    assert!(
        reverse
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:components.btn-set.default" && c.property == "existence"),
        "symmetric merge must record existence conflict for deleted ComponentSet variant"
    );
    validate_document_invariants(&reverse.document).expect("reverse candidate IR must be valid");
    akort_design::scene::expand_scene(&reverse.document, &NodeId::new("page-1"))
        .expect("reverse candidate IR must expand cleanly");
}

#[test]
fn validate_and_merge_memoize_diamond_instances_and_enforce_depth_and_override_cycles() {
    let build_diamond_doc = |levels: usize| -> AkDesignDocument {
        let mut doc = sample_base_document();
        for i in 0..levels {
            let comp_id = format!("c-{i}");
            let mut comp = make_node(
                &comp_id,
                Some(&format!("components.dag.c{i}")),
                NodeKind::Component,
                &format!("Comp {i}"),
                None,
                100.0,
                40.0,
            );
            comp.order_key = format!("b{i:02}");
            if i + 1 < levels {
                let next_comp_id = NodeId::new(format!("c-{}", i + 1));
                let left_id = format!("c-{i}-left");
                let right_id = format!("c-{i}-right");
                comp.children = vec![
                    NodeId::new(left_id.as_str()),
                    NodeId::new(right_id.as_str()),
                ];

                let mut left = make_node(
                    &left_id,
                    Some(&format!("components.dag.c{i}-left")),
                    NodeKind::Instance,
                    "Left",
                    Some(&comp_id),
                    50.0,
                    40.0,
                );
                left.order_key = "a0".to_owned();
                left.component_id = Some(next_comp_id.clone());

                let mut right = make_node(
                    &right_id,
                    Some(&format!("components.dag.c{i}-right")),
                    NodeKind::Instance,
                    "Right",
                    Some(&comp_id),
                    50.0,
                    40.0,
                );
                right.order_key = "a1".to_owned();
                right.component_id = Some(next_comp_id);

                doc.nodes.insert(left.id.clone(), left);
                doc.nodes.insert(right.id.clone(), right);
            } else {
                let mut leaf = make_node(
                    "leaf-label",
                    Some("leaf-label"),
                    NodeKind::Text,
                    "Label",
                    Some(&comp_id),
                    80.0,
                    20.0,
                );
                leaf.order_key = "a0".to_owned();
                comp.children = vec![leaf.id.clone()];
                doc.nodes.insert(leaf.id.clone(), leaf);
            }
            doc.pages[0].root_children.push(comp.id.clone());
            doc.nodes.insert(comp.id.clone(), comp);
        }

        let mut root_inst = make_node(
            "dag-root",
            Some("dashboard.dag-root"),
            NodeKind::Instance,
            "DAG Root",
            Some("body"),
            100.0,
            40.0,
        );
        root_inst.order_key = "a0".to_owned();
        root_inst.component_id = Some(NodeId::new("c-0"));
        root_inst.instance_overrides = vec![InstanceOverride {
            target_path: "Label".to_owned(),
            value: OverrideValue::Text("Memoized".to_owned()),
        }];
        doc.nodes
            .get_mut(&NodeId::new("body"))
            .expect("body")
            .children
            .push(root_inst.id.clone());
        doc.nodes.insert(root_inst.id.clone(), root_inst);
        doc
    };

    // 26 levels with 2 instances per level represents 2^25 expanded occurrences within MAX_INSTANCE_DEPTH.
    let doc26 = build_diamond_doc(26);
    validate_document_invariants(&doc26)
        .expect("26-level acyclic diamond DAG must validate rapidly via memoization");
    let merged26 = merge_scenes(&doc26, &doc26, &doc26)
        .expect("3-way merge of 26-level diamond DAG must finish cleanly");
    assert!(merged26.conflicts.is_empty());

    let doc33 = build_diamond_doc(33);
    assert!(
        matches!(
            validate_document_invariants(&doc33),
            Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                ..
            })
        ),
        "instance nesting deeper than MAX_INSTANCE_DEPTH must be rejected"
    );

    // Override-induced cycle must still be caught even when the target variant was memoized acyclic earlier.
    let mut cycle_doc = sample_base_document();
    let mut set_cycle = make_node(
        "set-cycle",
        Some("components.set-cycle"),
        NodeKind::ComponentSet,
        "CycleSet",
        None,
        120.0,
        40.0,
    );
    set_cycle.order_key = "b0".to_owned();
    set_cycle.children = vec![NodeId::new("var-default"), NodeId::new("var-back")];

    let mut var_default = make_node(
        "var-default",
        Some("components.set-cycle.default"),
        NodeKind::Component,
        "State=Default",
        Some("set-cycle"),
        120.0,
        40.0,
    );
    var_default.order_key = "a0".to_owned();

    let mut var_back = make_node(
        "var-back",
        Some("components.set-cycle.back"),
        NodeKind::Component,
        "State=Back",
        Some("set-cycle"),
        120.0,
        40.0,
    );
    var_back.order_key = "a1".to_owned();
    var_back.children = vec![NodeId::new("inst-to-outer")];

    let mut inst_to_outer = make_node(
        "inst-to-outer",
        Some("components.set-cycle.back-inst"),
        NodeKind::Instance,
        "To Outer",
        Some("var-back"),
        100.0,
        30.0,
    );
    inst_to_outer.order_key = "a0".to_owned();
    inst_to_outer.component_id = Some(NodeId::new("comp-outer"));

    let mut comp_outer = make_node(
        "comp-outer",
        Some("components.comp-outer"),
        NodeKind::Component,
        "Outer",
        None,
        140.0,
        50.0,
    );
    comp_outer.order_key = "b1".to_owned();
    comp_outer.children = vec![NodeId::new("inst-inner")];

    let mut inst_inner = make_node(
        "inst-inner",
        Some("inner"),
        NodeKind::Instance,
        "Inner",
        Some("comp-outer"),
        120.0,
        40.0,
    );
    inst_inner.order_key = "a0".to_owned();
    inst_inner.component_id = Some(NodeId::new("set-cycle"));

    let mut inst_prime = make_node(
        "inst-0-prime",
        Some("dashboard.inst-prime"),
        NodeKind::Instance,
        "Prime Memo",
        Some("body"),
        120.0,
        40.0,
    );
    inst_prime.order_key = "a0".to_owned();
    inst_prime.component_id = Some(NodeId::new("var-back"));

    let mut inst_cycle = make_node(
        "inst-1-cycle",
        Some("dashboard.inst-cycle"),
        NodeKind::Instance,
        "Trigger Cycle",
        Some("body"),
        140.0,
        50.0,
    );
    inst_cycle.order_key = "a1".to_owned();
    inst_cycle.component_id = Some(NodeId::new("comp-outer"));

    cycle_doc.pages[0].root_children.push(set_cycle.id.clone());
    cycle_doc.pages[0].root_children.push(comp_outer.id.clone());
    cycle_doc
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![inst_prime.id.clone(), inst_cycle.id.clone()];
    for node in [
        set_cycle,
        var_default,
        var_back,
        inst_to_outer,
        comp_outer,
        inst_inner,
        inst_prime,
        inst_cycle,
    ] {
        cycle_doc.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants(&cycle_doc)
        .expect("without redirecting override, var-back -> comp-outer -> var-default is acyclic");

    cycle_doc
        .nodes
        .get_mut(&NodeId::new("inst-1-cycle"))
        .expect("inst-1-cycle")
        .instance_overrides = vec![InstanceOverride {
        target_path: "inner/State".to_owned(),
        value: OverrideValue::Property(PropertyValue::from("Back")),
    }];
    assert!(
        matches!(
            validate_document_invariants(&cycle_doc),
            Err(DesignError::Validation(_))
        ),
        "override-induced cycle through memoized variant state must be rejected"
    );
}
