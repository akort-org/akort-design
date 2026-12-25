use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    ColorRgba, InstanceOverride, NodeId, NodeKind, OverrideValue, SharedStyle, SharedStyleKind,
    SourceId, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::limits::DesignLimits;
use akort_design::vcs::{validate_document_invariants, validate_document_invariants_with_limits};

use crate::common::{make_node, sample_base_document, solid_paint};

#[test]
fn validate_invariants_rejects_cycle_orphan_duplicate_source_id_dup_child_component_and_token() {
    let base = sample_base_document();
    validate_document_invariants(&base).expect("valid base passes");

    // 1. Cycle in parentage (A -> B -> A).
    let mut cyclic = base.clone();
    cyclic
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .clear();
    cyclic
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .parent = Some(NodeId::new("body"));
    cyclic
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(NodeId::new("body"));
    cyclic
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .parent = Some(NodeId::new("header"));
    cyclic
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(NodeId::new("header"));
    assert!(matches!(
        validate_document_invariants(&cyclic),
        Err(DesignError::Validation(_))
    ));

    // 2. Orphan / dangling parent ref.
    let mut dangling = base.clone();
    dangling
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .parent = Some(NodeId::new("nonexistent-parent"));
    assert!(matches!(
        validate_document_invariants(&dangling),
        Err(DesignError::Validation(_))
    ));

    // 3. Duplicate SourceId across two nodes.
    let mut dup_source = base.clone();
    dup_source
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .source_id = Some(SourceId::new("dashboard.header").expect("valid source id"));
    assert!(matches!(
        validate_document_invariants(&dup_source),
        Err(DesignError::Validation(_))
    ));

    // 4. Duplicate child entry in children.
    let mut dup_child = base.clone();
    dup_child
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .push(NodeId::new("body"));
    assert!(matches!(
        validate_document_invariants(&dup_child),
        Err(DesignError::Validation(_))
    ));

    // 5. Broken component_id reference (missing target & wrong target kind).
    let mut broken_comp = base.clone();
    let mut inst = make_node(
        "btn-inst",
        Some("dashboard.btn-inst"),
        NodeKind::Instance,
        "Button Instance",
        Some("body"),
        120.0,
        40.0,
    );
    inst.component_id = Some(NodeId::new("missing-component"));
    broken_comp
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(inst.id.clone());
    broken_comp.nodes.insert(inst.id.clone(), inst);
    assert!(matches!(
        validate_document_invariants(&broken_comp),
        Err(DesignError::Validation(_))
    ));

    // Pointing an Instance to a Frame instead of Component must also fail.
    broken_comp
        .nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .component_id = Some(NodeId::new("header"));
    assert!(matches!(
        validate_document_invariants(&broken_comp),
        Err(DesignError::Validation(_))
    ));

    // Valid Component target passes.
    let comp = make_node(
        "btn-comp",
        Some("components.button"),
        NodeKind::Component,
        "Button",
        None,
        120.0,
        40.0,
    );
    broken_comp.pages[0].root_children.push(comp.id.clone());
    broken_comp.nodes.insert(comp.id.clone(), comp);
    broken_comp
        .nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .component_id = Some(NodeId::new("btn-comp"));
    validate_document_invariants(&broken_comp).expect("valid instance -> component passes");

    // 6. Broken token reference.
    let mut broken_token = base.clone();
    broken_token
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .variable_bindings
        .fields
        .insert("fill".to_owned(), "$Theme.missing.token".to_owned());
    assert!(matches!(
        validate_document_invariants(&broken_token),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_dangling_style_refs() {
    let mut doc = sample_base_document();
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .style_refs
        .insert("fill".to_owned(), "CardFill".to_owned());
    validate_document_invariants(&doc).expect("existing style_ref must pass");

    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .style_refs
        .insert("fill".to_owned(), "MissingStyle".to_owned());
    assert!(matches!(
        validate_document_invariants(&doc),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_invalid_pinned_modes() {
    let mut doc = sample_base_document();
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Theme".to_owned(), "dark".to_owned());
    validate_document_invariants(&doc).expect("valid pinned mode by id must pass");

    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Theme".to_owned(), "Light".to_owned());
    validate_document_invariants(&doc).expect("valid pinned mode by name must pass");

    let mut bad_mode = doc.clone();
    bad_mode
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Theme".to_owned(), "sepia".to_owned());
    assert!(matches!(
        validate_document_invariants(&bad_mode),
        Err(DesignError::Validation(_))
    ));

    let mut bad_col = doc.clone();
    bad_col
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("NonexistentCollection".to_owned(), "dark".to_owned());
    assert!(matches!(
        validate_document_invariants(&bad_col),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_variable_alias_cycles_and_dangling_aliases() {
    let mut doc = sample_base_document();
    doc.collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "bg.card".to_owned(),
            VariableDef {
                name: "bg.card".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "dark".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "bg.surface".to_owned(),
                    },
                )]),
                description: None,
                semantic: None,
                usage: None,
            },
        );
    validate_document_invariants(&doc).expect("acyclic variable alias must pass");

    // 1. Direct 2-variable alias cycle within the same collection/mode.
    let mut cyclic = doc.clone();
    cyclic
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("bg.surface")
        .expect("bg.surface")
        .values_by_mode
        .insert(
            "dark".to_owned(),
            VariableValue::Alias {
                collection: "Theme".to_owned(),
                name: "bg.card".to_owned(),
            },
        );
    assert!(matches!(
        validate_document_invariants(&cyclic),
        Err(DesignError::Validation(_))
    ));

    // 2. Cross-collection alias cycle.
    let mut cross_cycle = doc.clone();
    cross_cycle.collections.insert(
        "Palette".to_owned(),
        VariableCollection {
            name: "Palette".to_owned(),
            default_mode: "base".to_owned(),
            modes: vec![VariableMode {
                id: "base".to_owned(),
                name: "Base".to_owned(),
            }],
            variables: BTreeMap::from([(
                "surface".to_owned(),
                VariableDef {
                    name: "surface".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "base".to_owned(),
                        VariableValue::Alias {
                            collection: "Theme".to_owned(),
                            name: "bg.surface".to_owned(),
                        },
                    )]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );
    cross_cycle
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("bg.surface")
        .expect("bg.surface")
        .values_by_mode
        .insert(
            "dark".to_owned(),
            VariableValue::Alias {
                collection: "Palette".to_owned(),
                name: "surface".to_owned(),
            },
        );
    assert!(matches!(
        validate_document_invariants(&cross_cycle),
        Err(DesignError::Validation(_))
    ));

    // 3. Dangling alias target.
    let mut dangling = doc.clone();
    dangling
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("bg.card")
        .expect("bg.card")
        .values_by_mode
        .insert(
            "dark".to_owned(),
            VariableValue::Alias {
                collection: "Theme".to_owned(),
                name: "nonexistent".to_owned(),
            },
        );
    assert!(matches!(
        validate_document_invariants(&dangling),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_resolver_aligned_styles_modes_and_alias_cycles() {
    let mut doc = sample_base_document();

    // Style lookup by display name when map key differs from SharedStyle::name.
    doc.styles.insert(
        "style_key_1".to_owned(),
        SharedStyle {
            name: "Surface Fill".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![solid_paint("#161a22", Some("$Theme.bg.surface"))],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .style_refs
        .insert("fill".to_owned(), "Surface Fill".to_owned());

    // Collection lookup by display name and case-insensitive mode matching in pinned_modes.
    doc.collections.insert(
        "col_brand".to_owned(),
        VariableCollection {
            name: "Brand Theme".to_owned(),
            default_mode: "dark".to_owned(),
            modes: vec![
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
            ],
            variables: BTreeMap::from([
                (
                    "a".to_owned(),
                    VariableDef {
                        name: "a".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            (
                                "dark".to_owned(),
                                VariableValue::Alias {
                                    collection: "Palette".to_owned(),
                                    name: "p1".to_owned(),
                                },
                            ),
                            (
                                "light".to_owned(),
                                VariableValue::Color(ColorRgba::from_hex("#ffffff").expect("hex")),
                            ),
                        ]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
                (
                    "b".to_owned(),
                    VariableDef {
                        name: "b".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            (
                                "dark".to_owned(),
                                VariableValue::Color(ColorRgba::from_hex("#111111").expect("hex")),
                            ),
                            (
                                "light".to_owned(),
                                VariableValue::Alias {
                                    collection: "Palette".to_owned(),
                                    name: "p2".to_owned(),
                                },
                            ),
                        ]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
            ]),
        },
    );
    doc.collections.insert(
        "Palette".to_owned(),
        VariableCollection {
            name: "Palette".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "p1".to_owned(),
                    VariableDef {
                        name: "p1".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Alias {
                                collection: "Brand Theme".to_owned(),
                                name: "b".to_owned(),
                            },
                        )]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
                (
                    "p2".to_owned(),
                    VariableDef {
                        name: "p2".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Alias {
                                collection: "Brand Theme".to_owned(),
                                name: "a".to_owned(),
                            },
                        )]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
            ]),
        },
    );
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Brand Theme".to_owned(), "dArK".to_owned());

    // Valid cross-collection distinct-mode aliases + display-name refs + case-insensitive mode pass.
    validate_document_invariants(&doc)
        .expect("consistent-mode cross-collection aliases and resolver-aligned refs must pass");

    // Case/name-matched alias cycle `a[dark] -> b[Dark] -> a[dark]` must be rejected.
    let mut mixed_case_cycle = sample_base_document();
    mixed_case_cycle
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "alias.a".to_owned(),
            VariableDef {
                name: "alias.a".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "dark".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "alias.b".to_owned(),
                    },
                )]),
                description: None,
                semantic: None,
                usage: None,
            },
        );
    mixed_case_cycle
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "alias.b".to_owned(),
            VariableDef {
                name: "alias.b".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "Dark".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "alias.a".to_owned(),
                    },
                )]),
                description: None,
                semantic: None,
                usage: None,
            },
        );
    assert!(matches!(
        validate_document_invariants(&mixed_case_cycle),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_empty_modes_exact_lookup_and_late_variable_cycle() {
    // 1. When `col.modes` is empty, `values_by_mode` uses exact key lookup (no case-insensitive folding).
    let mut exact_doc = sample_base_document();
    exact_doc.collections.insert(
        "RawTokens".to_owned(),
        VariableCollection {
            name: "RawTokens".to_owned(),
            default_mode: String::new(),
            modes: Vec::new(),
            variables: BTreeMap::from([
                (
                    "a".to_owned(),
                    VariableDef {
                        name: "a".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "dark".to_owned(),
                            VariableValue::Alias {
                                collection: "RawTokens".to_owned(),
                                name: "b".to_owned(),
                            },
                        )]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
                (
                    "b".to_owned(),
                    VariableDef {
                        name: "b".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Dark".to_owned(),
                            VariableValue::Alias {
                                collection: "RawTokens".to_owned(),
                                name: "a".to_owned(),
                            },
                        )]),
                        description: None,
                        semantic: None,
                        usage: None,
                    },
                ),
            ]),
        },
    );
    validate_document_invariants(&exact_doc)
        .expect("empty col.modes must not fold distinct-case keys into a false cycle");

    // 2. A late variable cycle after a long acyclic alias chain must still be detected cleanly.
    let mut late_cycle = sample_base_document();
    let mut vars = BTreeMap::new();
    for idx in 0..200usize {
        let key = format!("a_{idx:03}");
        let val = if idx + 1 < 200 {
            VariableValue::Alias {
                collection: "Chain".to_owned(),
                name: format!("a_{:03}", idx + 1),
            }
        } else {
            VariableValue::Float(1.0)
        };
        vars.insert(
            key.clone(),
            VariableDef {
                name: key,
                var_type: VariableType::Float,
                values_by_mode: BTreeMap::from([("default".to_owned(), val)]),
                description: None,
                semantic: None,
                usage: None,
            },
        );
    }
    vars.insert(
        "z_cycle_1".to_owned(),
        VariableDef {
            name: "z_cycle_1".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([(
                "default".to_owned(),
                VariableValue::Alias {
                    collection: "Chain".to_owned(),
                    name: "z_cycle_2".to_owned(),
                },
            )]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "z_cycle_2".to_owned(),
        VariableDef {
            name: "z_cycle_2".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([(
                "default".to_owned(),
                VariableValue::Alias {
                    collection: "Chain".to_owned(),
                    name: "z_cycle_1".to_owned(),
                },
            )]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    late_cycle.collections.insert(
        "Chain".to_owned(),
        VariableCollection {
            name: "Chain".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: vars,
        },
    );
    assert!(matches!(
        validate_document_invariants(&late_cycle),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_document_invariants_with_limits_honors_custom_caps() {
    let mut doc = sample_base_document();
    let mut comp_a = make_node(
        "comp-a",
        Some("components.limit.a"),
        NodeKind::Component,
        "Comp A",
        None,
        120.0,
        60.0,
    );
    comp_a.order_key = "b0".to_owned();
    comp_a.children = vec![NodeId::new("inner-inst")];

    let mut inner_inst = make_node(
        "inner-inst",
        Some("components.limit.a.inner"),
        NodeKind::Instance,
        "Inner Inst",
        Some("comp-a"),
        100.0,
        40.0,
    );
    inner_inst.order_key = "a0".to_owned();
    inner_inst.component_id = Some(NodeId::new("comp-b"));

    let mut comp_b = make_node(
        "comp-b",
        Some("components.limit.b"),
        NodeKind::Component,
        "Comp B",
        None,
        100.0,
        40.0,
    );
    comp_b.order_key = "b1".to_owned();
    comp_b.children = vec![NodeId::new("leaf-frame")];

    let mut leaf_frame = make_node(
        "leaf-frame",
        Some("components.limit.b.leaf"),
        NodeKind::Frame,
        "Leaf Frame",
        Some("comp-b"),
        80.0,
        20.0,
    );
    leaf_frame.order_key = "a0".to_owned();

    let mut outer_inst = make_node(
        "outer-inst",
        Some("dashboard.limit.outer"),
        NodeKind::Instance,
        "Outer Inst",
        Some("body"),
        120.0,
        60.0,
    );
    outer_inst.order_key = "a0".to_owned();
    outer_inst.component_id = Some(NodeId::new("comp-a"));

    doc.pages[0].root_children.push(comp_a.id.clone());
    doc.pages[0].root_children.push(comp_b.id.clone());
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(outer_inst.id.clone());
    for node in [comp_a, inner_inst, comp_b, leaf_frame, outer_inst] {
        doc.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants(&doc).expect("valid 3-level chain passes default invariants");
    validate_document_invariants_with_limits(&doc, &DesignLimits::default())
        .expect("default limits accept 3-level chain");
    assert!(matches!(
        validate_document_invariants_with_limits(
            &doc,
            &DesignLimits {
                max_instance_depth: 1,
                ..DesignLimits::default()
            }
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_INSTANCE_DEPTH",
            max: 1,
            ..
        })
    ));
    assert!(matches!(
        validate_document_invariants_with_limits(
            &doc,
            &DesignLimits {
                max_expanded_instances: 1,
                ..DesignLimits::default()
            }
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_EXPANDED_INSTANCES",
            max: 1,
            ..
        })
    ));
    validate_document_invariants_with_limits(&doc, &DesignLimits::large_file())
        .expect("large_file limits accept 3-level chain");
}

#[test]
fn validate_invariants_rejects_wrapper_elided_override_component_swap_cycle() {
    let mut base = sample_base_document();

    let mut comp_a = make_node(
        "comp-a",
        Some("components.f187.a"),
        NodeKind::Component,
        "CompA",
        None,
        160.0,
        80.0,
    );
    comp_a.order_key = "b0".to_owned();
    comp_a.children = vec![NodeId::new("wrapper")];

    let mut wrapper = make_node(
        "wrapper",
        Some("components.f187.a.wrapper"),
        NodeKind::Frame,
        "Wrapper",
        Some("comp-a"),
        140.0,
        60.0,
    );
    wrapper.order_key = "a0".to_owned();
    wrapper.children = vec![NodeId::new("slot")];

    let mut slot = make_node(
        "slot",
        Some("components.f187.a.slot"),
        NodeKind::Instance,
        "Slot",
        Some("wrapper"),
        120.0,
        40.0,
    );
    slot.order_key = "a0".to_owned();
    slot.component_id = Some(NodeId::new("comp-b"));

    let mut comp_b = make_node(
        "comp-b",
        Some("components.f187.b"),
        NodeKind::Component,
        "CompB",
        None,
        120.0,
        40.0,
    );
    comp_b.order_key = "b1".to_owned();
    comp_b.children = vec![NodeId::new("inner")];

    let mut inner = make_node(
        "inner",
        Some("components.f187.b.inner"),
        NodeKind::Instance,
        "Inner",
        Some("comp-b"),
        80.0,
        24.0,
    );
    inner.order_key = "a0".to_owned();
    inner.component_id = Some(NodeId::new("comp-c"));

    let mut comp_c = make_node(
        "comp-c",
        Some("components.f187.c"),
        NodeKind::Component,
        "CompC",
        None,
        80.0,
        24.0,
    );
    comp_c.order_key = "b2".to_owned();
    comp_c.children = vec![NodeId::new("leaf-c")];

    let mut leaf_c = make_node(
        "leaf-c",
        Some("components.f187.c.leaf"),
        NodeKind::Frame,
        "LeafC",
        Some("comp-c"),
        40.0,
        16.0,
    );
    leaf_c.order_key = "a0".to_owned();

    let mut comp_d = make_node(
        "comp-d",
        Some("components.f187.d"),
        NodeKind::Component,
        "CompD",
        None,
        80.0,
        24.0,
    );
    comp_d.order_key = "b3".to_owned();
    comp_d.children = vec![NodeId::new("leaf-d")];

    let mut leaf_d = make_node(
        "leaf-d",
        Some("components.f187.d.leaf"),
        NodeKind::Frame,
        "LeafD",
        Some("comp-d"),
        40.0,
        16.0,
    );
    leaf_d.order_key = "a0".to_owned();

    let mut outer_inst = make_node(
        "outer-inst",
        Some("dashboard.f187.outer"),
        NodeKind::Instance,
        "OuterInst",
        Some("body"),
        160.0,
        80.0,
    );
    outer_inst.order_key = "a0".to_owned();
    outer_inst.component_id = Some(NodeId::new("comp-a"));
    outer_inst.instance_overrides = vec![InstanceOverride {
        target_path: "slot/inner".to_owned(),
        value: OverrideValue::ComponentSwap(NodeId::new("comp-d")),
    }];

    base.pages[0].root_children.extend([
        comp_a.id.clone(),
        comp_b.id.clone(),
        comp_c.id.clone(),
        comp_d.id.clone(),
    ]);
    base.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(outer_inst.id.clone());
    for node in [
        comp_a, wrapper, slot, comp_b, inner, comp_c, leaf_c, comp_d, leaf_d, outer_inst,
    ] {
        base.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants_with_limits(&base, &DesignLimits::default())
        .expect("acyclic wrapper-elided ComponentSwap must pass invariants");

    let mut cyclic = base.clone();
    cyclic
        .nodes
        .get_mut(&NodeId::new("outer-inst"))
        .expect("outer-inst")
        .instance_overrides[0]
        .value = OverrideValue::ComponentSwap(NodeId::new("comp-a"));
    match validate_document_invariants_with_limits(&cyclic, &DesignLimits::default()) {
        Err(DesignError::Validation(msg)) => assert!(
            msg.contains("component instancing cycle"),
            "expected component instancing cycle error, got: {msg}"
        ),
        other => panic!("expected component instancing cycle validation error, got: {other:?}"),
    }

    // Also verify nested `NodeKind::Component` wrapper elision: `comp-a -> wrapper(Component) -> slot(comp-b) -> inner(comp-c)`.
    let mut comp_wrapper_cyclic = cyclic.clone();
    comp_wrapper_cyclic
        .nodes
        .get_mut(&NodeId::new("wrapper"))
        .expect("wrapper")
        .kind = NodeKind::Component;
    match validate_document_invariants_with_limits(&comp_wrapper_cyclic, &DesignLimits::default()) {
        Err(DesignError::Validation(msg)) => assert!(
            msg.contains("component instancing cycle"),
            "expected component instancing cycle error for Component wrapper, got: {msg}"
        ),
        other => panic!(
            "expected component instancing cycle validation error for Component wrapper, got: {other:?}"
        ),
    }

    // Also verify double-wrapped elision: comp-b wraps `inner` in a Frame as well.
    let mut double_wrapped = base;
    let mut b_wrapper = make_node(
        "b-wrapper",
        Some("components.f187.b.wrapper"),
        NodeKind::Frame,
        "BWrapper",
        Some("comp-b"),
        100.0,
        32.0,
    );
    b_wrapper.order_key = "a0".to_owned();
    b_wrapper.children = vec![NodeId::new("inner")];
    double_wrapped
        .nodes
        .get_mut(&NodeId::new("comp-b"))
        .expect("comp-b")
        .children = vec![b_wrapper.id.clone()];
    double_wrapped
        .nodes
        .get_mut(&NodeId::new("inner"))
        .expect("inner")
        .parent = Some(b_wrapper.id.clone());
    double_wrapped.nodes.insert(b_wrapper.id.clone(), b_wrapper);

    validate_document_invariants_with_limits(&double_wrapped, &DesignLimits::default())
        .expect("acyclic double-wrapped elided ComponentSwap must pass invariants");

    double_wrapped
        .nodes
        .get_mut(&NodeId::new("outer-inst"))
        .expect("outer-inst")
        .instance_overrides[0]
        .value = OverrideValue::ComponentSwap(NodeId::new("comp-a"));
    match validate_document_invariants_with_limits(&double_wrapped, &DesignLimits::default()) {
        Err(DesignError::Validation(msg)) => assert!(
            msg.contains("component instancing cycle"),
            "expected component instancing cycle error, got: {msg}"
        ),
        other => panic!("expected component instancing cycle validation error, got: {other:?}"),
    }
}
