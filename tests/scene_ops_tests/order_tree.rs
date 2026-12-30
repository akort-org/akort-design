use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, Align, AutoLayout, BlendMode, ColorRgba, ConstraintAxis, Constraints,
    CornerRadii, Effect, EffectKind, GridPlacement, InstanceOverride, Justify, LayoutBox,
    LayoutMode, NodeId, NodeKind, OccurrenceId, OverrideValue, Padding, PageMeta, Paint, PaintKind,
    SizingMode, SourceId, Stroke, StrokeWeights, Transform2D, WireGuid,
};
use akort_design::limits::{DesignLimits, MAX_AST_DEPTH, MAX_EXPANDED_INSTANCES};
use akort_design::scene::{
    ancestors, disambiguate_source_id, emit_metadata_xml, expand_scene, expand_scene_with_limits,
    expand_subtree, expand_subtree_with_limits, generate_order_keys, is_valid_order_key,
    mint_wire_guid, order_key_between, order_key_first, slugify_source_id, subtree_ids,
    validate_tree, validate_tree_with_limits,
};

use crate::common::make_node;

#[test]
fn order_keys_monotonic_and_edge_cases() {
    let first = order_key_first();
    assert!(is_valid_order_key(&first));

    // Repeated insertions at the front (strictly decreasing).
    let mut front = first.clone();
    for _ in 0..120 {
        let next = order_key_between(None, Some(&front)).expect("front insert");
        assert!(is_valid_order_key(&next));
        assert!(next < front, "{next:?} must be < {front:?}");
        front = next;
    }

    // Repeated insertions at the back (strictly increasing).
    let mut back = first.clone();
    for _ in 0..120 {
        let next = order_key_between(Some(&back), None).expect("back insert");
        assert!(is_valid_order_key(&next));
        assert!(next > back, "{next:?} must be > {back:?}");
        back = next;
    }

    // Repeated bisections between adjacent characters "a" and "b".
    let mut lo = "a".to_owned();
    let hi = "b".to_owned();
    for _ in 0..100 {
        let mid = order_key_between(Some(&lo), Some(&hi)).expect("adjacent bisection");
        assert!(is_valid_order_key(&mid));
        assert!(lo < mid && mid < hi, "{lo:?} < {mid:?} < {hi:?}");
        lo = mid;
    }

    // Bulk generation strictly increasing.
    let bulk = generate_order_keys(250);
    assert_eq!(bulk.len(), 250);
    for w in bulk.windows(2) {
        assert!(is_valid_order_key(&w[0]));
        assert!(is_valid_order_key(&w[1]));
        assert!(w[0] < w[1]);
    }

    // Reversed / invalid bounds rejected.
    assert!(matches!(
        order_key_between(Some("b"), Some("a")),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        order_key_between(Some("a"), Some("a")),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        order_key_between(Some("bad key"), None),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        order_key_between(None, Some("!")),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        order_key_between(Some("a"), Some("a!")),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn source_id_disambiguation_and_wire_guid_minting() {
    assert_eq!(slugify_source_id("Header Title"), "header-title");
    assert_eq!(
        slugify_source_id("123 Main.Nav Item!"),
        "n-123-main.nav-item"
    );
    assert_eq!(slugify_source_id("???"), "node");

    let mut used = BTreeSet::new();
    let id1 = disambiguate_source_id("foo", &used);
    assert_eq!(id1.as_str(), "foo");
    used.insert(id1.as_str().to_owned());

    let id2 = disambiguate_source_id("foo", &used);
    assert_eq!(id2.as_str(), "foo-2");
    used.insert(id2.as_str().to_owned());

    let id3 = disambiguate_source_id("foo", &used);
    assert_eq!(id3.as_str(), "foo-3");

    let mut used_guids = BTreeSet::new();
    let g1 = mint_wire_guid("screen/header", &used_guids);
    let g1_repeat = mint_wire_guid("screen/header", &used_guids);
    assert_eq!(g1, g1_repeat);
    assert_ne!(g1, WireGuid::new(0, 0));

    used_guids.insert(g1);
    let g2 = mint_wire_guid("screen/header", &used_guids);
    assert_ne!(g1, g2);
}

#[test]
fn tree_validation_rejects_cycles_orphans_and_dangling_refs() {
    let mut doc = AkDesignDocument {
        name: "Valid".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("root")],
        }],
        ..AkDesignDocument::default()
    };
    let mut root = make_node("root", NodeKind::Frame, "Root");
    root.children = vec![NodeId::new("child")];
    let mut child = make_node("child", NodeKind::Text, "Child");
    child.parent = Some(NodeId::new("root"));
    doc.nodes.insert(root.id.clone(), root);
    doc.nodes.insert(child.id.clone(), child);

    validate_tree(&doc).expect("valid tree");

    // 1. Orphan node pointing to non-existent parent.
    let mut orphan_doc = doc.clone();
    let mut orphan = make_node("orphan", NodeKind::Rectangle, "Orphan");
    orphan.parent = Some(NodeId::new("missing-parent"));
    orphan_doc.nodes.insert(orphan.id.clone(), orphan);
    assert!(matches!(
        validate_tree(&orphan_doc),
        Err(DesignError::Validation(_))
    ));

    // 2. Disconnected 2-node cycle.
    let mut cycle_doc = doc.clone();
    let mut a = make_node("cyc-a", NodeKind::Frame, "A");
    a.parent = Some(NodeId::new("cyc-b"));
    a.children = vec![NodeId::new("cyc-b")];
    let mut b = make_node("cyc-b", NodeKind::Frame, "B");
    b.parent = Some(NodeId::new("cyc-a"));
    b.children = vec![NodeId::new("cyc-a")];
    cycle_doc.nodes.insert(a.id.clone(), a);
    cycle_doc.nodes.insert(b.id.clone(), b);
    assert!(matches!(
        validate_tree(&cycle_doc),
        Err(DesignError::Validation(_))
    ));

    // 3. Dangling child reference.
    let mut dangling_doc = doc.clone();
    dangling_doc
        .nodes
        .get_mut(&NodeId::new("child"))
        .expect("child")
        .children
        .push(NodeId::new("ghost"));
    assert!(matches!(
        validate_tree(&dangling_doc),
        Err(DesignError::Validation(_))
    ));

    // 4. Duplicate child entry.
    let mut dup_doc = doc;
    dup_doc
        .nodes
        .get_mut(&NodeId::new("root"))
        .expect("root")
        .children
        .push(NodeId::new("child"));
    assert!(matches!(
        validate_tree(&dup_doc),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_tree_rejects_duplicate_pages_shared_roots_and_invalid_instances() {
    let mut doc = AkDesignDocument {
        name: "Invariants".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("root"), NodeId::new("inst")],
        }],
        ..AkDesignDocument::default()
    };
    let mut root = make_node("root", NodeKind::Frame, "Root");
    root.parent = Some(NodeId::new("page-1"));
    let comp = make_node("comp", NodeKind::Component, "Comp");
    let mut inst = make_node("inst", NodeKind::Instance, "Inst");
    inst.parent = Some(NodeId::new("page-1"));
    inst.component_id = Some(NodeId::new("comp"));
    for n in [root, comp, inst] {
        doc.nodes.insert(n.id.clone(), n);
    }
    validate_tree(&doc).expect("valid doc");

    let mut dup_page = doc.clone();
    dup_page.pages.push(PageMeta {
        id: NodeId::new("page-1"),
        name: "Duplicate".to_owned(),
        background: None,
        background_token: None,
        root_children: Vec::new(),
    });
    assert!(matches!(
        validate_tree(&dup_page),
        Err(DesignError::Validation(_))
    ));

    let mut shared_root = doc.clone();
    shared_root.pages.push(PageMeta {
        id: NodeId::new("page-2"),
        name: "Second".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("root")],
    });
    assert!(matches!(
        validate_tree(&shared_root),
        Err(DesignError::Validation(_))
    ));

    let mut dangling_inst = doc.clone();
    dangling_inst
        .nodes
        .get_mut(&NodeId::new("inst"))
        .expect("inst")
        .component_id = Some(NodeId::new("missing-comp"));
    assert!(matches!(
        validate_tree(&dangling_inst),
        Err(DesignError::Validation(_))
    ));

    let mut non_comp_inst = doc;
    non_comp_inst
        .nodes
        .get_mut(&NodeId::new("inst"))
        .expect("inst")
        .component_id = Some(NodeId::new("root"));
    assert!(matches!(
        validate_tree(&non_comp_inst),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn order_key_between_allows_valid_min_boundary_prefixes() {
    let cases = [
        (None, Some("!!")),
        (None, Some("!!!")),
        (Some("a"), Some("a!!")),
        (Some("!"), Some("!!!")),
        (None, Some("!!\"")),
        (Some("a"), Some("a!P")),
    ];
    for (lower, upper) in cases {
        let key = order_key_between(lower, upper)
            .unwrap_or_else(|err| panic!("expected key for ({lower:?}, {upper:?}): {err}"));
        assert!(is_valid_order_key(&key), "invalid key {key:?}");
        if let Some(lo) = lower {
            assert!(lo < key.as_str(), "{lo:?} must be < {key:?}");
        }
        if let Some(hi) = upper {
            assert!(key.as_str() < hi, "{key:?} must be < {hi:?}");
        }
    }

    let mut upper = "!!!!!".to_owned();
    while upper.len() > 1 {
        let next = order_key_between(None, Some(&upper)).expect("prefix below repeated min key");
        assert!(is_valid_order_key(&next));
        assert!(next < upper, "{next:?} must be < {upper:?}");
        upper = next;
    }
    assert_eq!(upper, "!");
    assert!(matches!(
        order_key_between(None, Some(&upper)),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn occurrence_id_uses_node_id_when_source_id_differs() {
    let mut root = make_node("node-root-id", NodeKind::Frame, "Root");
    root.source_id = Some(SourceId::new("pretty-root").expect("sid"));
    root.parent = Some(NodeId::new("page-1"));
    root.children = vec![NodeId::new("node-leaf-id")];

    let mut leaf = make_node("node-leaf-id", NodeKind::Text, "Leaf");
    leaf.source_id = Some(SourceId::new("pretty-leaf").expect("sid"));
    leaf.parent = Some(NodeId::new("node-root-id"));

    let mut doc = AkDesignDocument {
        name: "Keyspace".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("node-root-id")],
        }],
        ..AkDesignDocument::default()
    };
    doc.nodes.insert(root.id.clone(), root);
    doc.nodes.insert(leaf.id.clone(), leaf);

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    assert!(expanded.contains_key(&OccurrenceId::new("node-root-id")));
    assert!(expanded.contains_key(&OccurrenceId::new("node-root-id/node-leaf-id")));
    assert!(!expanded.contains_key(&OccurrenceId::new("pretty-root")));
    assert!(!expanded.contains_key(&OccurrenceId::new("pretty-root/pretty-leaf")));

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("node-root-id/node-leaf-id"),
        LayoutBox {
            x: 12.0,
            y: 34.0,
            width: 56.0,
            height: 78.0,
            ..LayoutBox::default()
        },
    );
    let xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("node-leaf-id")), None).expect("xml");
    assert!(
        xml.contains(
            r#"<text id="pretty-leaf" name="Leaf" x="12" y="34" width="56" height="78"/>"#
        ),
        "unexpected xml:\n{xml}"
    );
}

#[test]
fn total_visits_and_max_ast_depth_limits_enforced() {
    // Colliding repeated child edges still hit MAX_EXPANDED_INSTANCES via total_visits.
    let mut fan_doc = AkDesignDocument::default();
    for lvl in 0..14usize {
        let mut comp = make_node(&format!("cf-{lvl}"), NodeKind::Component, "Lvl");
        if lvl + 1 < 14 {
            let sub_id = format!("sub-{lvl}");
            comp.children = vec![NodeId::new(&sub_id), NodeId::new(&sub_id)];
            let mut inst = make_node(&sub_id, NodeKind::Instance, "Sub");
            inst.parent = Some(comp.id.clone());
            inst.component_id = Some(NodeId::new(format!("cf-{}", lvl + 1)));
            fan_doc.nodes.insert(inst.id.clone(), inst);
        }
        fan_doc.nodes.insert(comp.id.clone(), comp);
    }
    let mut fan_root = make_node("cf-root", NodeKind::Instance, "Root");
    fan_root.component_id = Some(NodeId::new("cf-0"));
    fan_doc.nodes.insert(fan_root.id.clone(), fan_root);
    assert!(matches!(
        expand_subtree(&fan_doc, &NodeId::new("cf-root")),
        Err(DesignError::LimitExceeded {
            limit: "MAX_EXPANDED_INSTANCES",
            max,
            ..
        }) if max == MAX_EXPANDED_INSTANCES as u64
    ));

    let total_nodes = MAX_AST_DEPTH + 2;
    let mut deep_doc = AkDesignDocument {
        name: "Deep".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("d-0")],
        }],
        ..AkDesignDocument::default()
    };
    for i in 0..total_nodes {
        let id = format!("d-{i}");
        let mut node = make_node(&id, NodeKind::Frame, &id);
        node.parent = if i == 0 {
            Some(NodeId::new("page-1"))
        } else {
            Some(NodeId::new(format!("d-{}", i - 1)))
        };
        if i + 1 < total_nodes {
            node.children = vec![NodeId::new(format!("d-{}", i + 1))];
        }
        deep_doc.nodes.insert(node.id.clone(), node);
    }
    let deepest_id = NodeId::new(format!("d-{}", total_nodes - 1));

    assert!(matches!(
        expand_scene(&deep_doc, &NodeId::new("page-1")),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max,
            ..
        }) if max == MAX_AST_DEPTH as u64
    ));
    assert!(matches!(
        validate_tree(&deep_doc),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max,
            ..
        }) if max == MAX_AST_DEPTH as u64
    ));
    assert!(matches!(
        subtree_ids(&deep_doc, &NodeId::new("d-0")),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max,
            ..
        }) if max == MAX_AST_DEPTH as u64
    ));
    assert!(matches!(
        ancestors(&deep_doc, &deepest_id),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max,
            ..
        }) if max == MAX_AST_DEPTH as u64
    ));
    assert!(matches!(
        emit_metadata_xml(&deep_doc, &BTreeMap::new(), Some(&NodeId::new("d-0")), None),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max,
            ..
        }) if max == MAX_AST_DEPTH as u64
    ));
    assert!(matches!(
        emit_metadata_xml(&deep_doc, &BTreeMap::new(), Some(&deepest_id), Some(0)),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max,
            ..
        }) if max == MAX_AST_DEPTH as u64
    ));
}

#[test]
fn instance_inherits_component_layout_and_style_while_preserving_overrides() {
    let comp_fill = Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            token_ref: None,
        },
        ..Paint::default()
    };
    let inst_fill = Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            token_ref: None,
        },
        ..Paint::default()
    };
    let comp_auto_layout = AutoLayout {
        mode: LayoutMode::Vertical,
        justify: Justify::SpaceBetween,
        align_items: Align::Center,
        gap: 12.0,
        padding: Padding::uniform(16.0),
        ..AutoLayout::default()
    };
    let comp_stroke = Stroke {
        weight: 2.0,
        ..Stroke::default()
    };
    let comp_stroke_weights = StrokeWeights {
        top: 1.0,
        right: 2.0,
        bottom: 3.0,
        left: 4.0,
    };
    let comp_effect = Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 8.0 },
        color_token: None,
    };

    let mut comp = make_node("comp-card", NodeKind::Component, "Card");
    comp.auto_layout = Some(comp_auto_layout.clone());
    comp.fills = vec![comp_fill.clone()];
    comp.strokes = vec![comp_stroke.clone()];
    comp.stroke_weights = Some(comp_stroke_weights);
    comp.effects = vec![comp_effect.clone()];
    comp.clips_content = true;
    comp.corner_radii = CornerRadii::uniform(12.0);
    comp.corner_smoothing = 0.6;
    comp.width = 320.0;
    comp.height = 180.0;
    comp.min_width = Some(200.0);
    comp.max_width = Some(600.0);
    comp.min_height = Some(100.0);
    comp.max_height = Some(400.0);

    let mut inst_inherit = make_node("inst-inherit", NodeKind::Instance, "Inherited");
    inst_inherit.parent = Some(NodeId::new("page-1"));
    inst_inherit.component_id = Some(NodeId::new("comp-card"));
    inst_inherit.transform = Transform2D {
        m02: 40.0,
        m12: 80.0,
        ..Transform2D::identity()
    };
    inst_inherit.width = 420.0;
    inst_inherit.layout_sizing_h = SizingMode::Fill;
    inst_inherit.layout_sizing_v = SizingMode::Hug;
    inst_inherit.layout_grow = 1.0;
    inst_inherit.align_self = Some(Align::Stretch);
    inst_inherit.layout_positioning_absolute = true;
    inst_inherit.grid_placement = Some(GridPlacement {
        row: Some(2),
        col: Some(1),
        row_span: 1,
        col_span: 2,
        ..GridPlacement::default()
    });
    inst_inherit.constraints = Constraints {
        horizontal: ConstraintAxis::Stretch,
        vertical: ConstraintAxis::Max,
    };
    inst_inherit.rotation = 15.0;
    inst_inherit.state_opacity(0.75);

    let mut inst_override = make_node("inst-override", NodeKind::Instance, "Override");
    inst_override.parent = Some(NodeId::new("page-1"));
    inst_override.component_id = Some(NodeId::new("comp-card"));
    inst_override.fills = vec![inst_fill.clone()];

    let mut outer_comp = make_node("outer-comp", NodeKind::Component, "Outer");
    outer_comp.children = vec![NodeId::new("inner-inst")];
    let mut inner_inst = make_node("inner-inst", NodeKind::Instance, "Inner");
    inner_inst.parent = Some(NodeId::new("outer-comp"));
    inner_inst.component_id = Some(NodeId::new("comp-card"));

    let mut outer_inst = make_node("outer-inst", NodeKind::Instance, "OuterInst");
    outer_inst.parent = Some(NodeId::new("page-1"));
    outer_inst.component_id = Some(NodeId::new("outer-comp"));
    outer_inst.instance_overrides = vec![InstanceOverride {
        target_path: "inner-inst".to_owned(),
        value: OverrideValue::Fills(Vec::new()),
    }];

    let mut doc = AkDesignDocument {
        name: "Inherit".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![
                NodeId::new("inst-inherit"),
                NodeId::new("inst-override"),
                NodeId::new("outer-inst"),
            ],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        comp,
        inst_inherit,
        inst_override,
        outer_comp,
        inner_inst,
        outer_inst,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    let eff = &expanded[&OccurrenceId::new("inst-inherit")].effective_node;
    assert_eq!(eff.auto_layout.as_ref(), Some(&comp_auto_layout));
    assert_eq!(eff.fills, vec![comp_fill]);
    assert_eq!(eff.strokes, vec![comp_stroke]);
    assert_eq!(eff.stroke_weights, Some(comp_stroke_weights));
    assert_eq!(eff.effects, vec![comp_effect]);
    assert!(eff.clips_content);
    assert_eq!(eff.corner_radii, CornerRadii::uniform(12.0));
    assert_eq!(eff.corner_smoothing, 0.6);
    assert_eq!(eff.width, 420.0);
    assert_eq!(eff.height, 180.0);
    assert_eq!(eff.min_width, Some(200.0));
    assert_eq!(eff.max_width, Some(600.0));
    assert_eq!(eff.min_height, Some(100.0));
    assert_eq!(eff.max_height, Some(400.0));
    assert_eq!(eff.transform.m02, 40.0);
    assert_eq!(eff.transform.m12, 80.0);
    assert_eq!(eff.layout_sizing_h, SizingMode::Fill);
    assert_eq!(eff.layout_sizing_v, SizingMode::Hug);
    assert_eq!(eff.layout_grow, 1.0);
    assert_eq!(eff.align_self, Some(Align::Stretch));
    assert!(eff.layout_positioning_absolute);
    assert_eq!(
        eff.grid_placement,
        Some(GridPlacement {
            row: Some(2),
            col: Some(1),
            row_span: 1,
            col_span: 2,
            ..GridPlacement::default()
        })
    );
    assert_eq!(
        eff.constraints,
        Constraints {
            horizontal: ConstraintAxis::Stretch,
            vertical: ConstraintAxis::Max,
        }
    );
    assert_eq!(eff.rotation, 15.0);
    assert_eq!(eff.opacity, 0.75);

    let eff_override = &expanded[&OccurrenceId::new("inst-override")].effective_node;
    assert_eq!(eff_override.fills, vec![inst_fill]);

    let eff_cleared = &expanded[&OccurrenceId::new("outer-inst/inner-inst")].effective_node;
    assert!(eff_cleared.fills.is_empty());
}

#[test]
fn validate_tree_and_expand_with_limits_honor_custom_limits() {
    let page_id = NodeId::new("page-1");
    let root_id = NodeId::new("root");
    let mut doc = AkDesignDocument {
        name: "CustomLimits".to_owned(),
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![root_id.clone()],
        }],
        ..AkDesignDocument::default()
    };
    let ids = ["root", "n1", "n2", "n3", "n4", "n5"];
    for (i, id) in ids.iter().enumerate() {
        let mut node = make_node(id, NodeKind::Frame, id);
        node.parent = if i == 0 {
            Some(page_id.clone())
        } else {
            Some(NodeId::new(ids[i - 1]))
        };
        if i + 1 < ids.len() {
            node.children = vec![NodeId::new(ids[i + 1])];
        }
        doc.nodes.insert(node.id.clone(), node);
    }

    let tight = DesignLimits {
        max_ast_depth: 3,
        ..DesignLimits::default()
    };
    assert!(matches!(
        validate_tree_with_limits(&doc, &tight),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max: 3,
            ..
        })
    ));
    assert!(validate_tree_with_limits(&doc, &DesignLimits::default()).is_ok());

    let tight_visits = DesignLimits {
        max_expanded_instances: 3,
        ..DesignLimits::default()
    };
    assert!(matches!(
        expand_scene_with_limits(&doc, &page_id, &tight_visits),
        Err(DesignError::LimitExceeded {
            limit: "MAX_EXPANDED_INSTANCES",
            max: 3,
            ..
        })
    ));
    assert_eq!(
        expand_scene_with_limits(&doc, &page_id, &DesignLimits::default())
            .expect("default expand_scene")
            .len(),
        ids.len()
    );

    let tight_depth = DesignLimits {
        max_ast_depth: 3,
        ..DesignLimits::default()
    };
    assert!(matches!(
        expand_subtree_with_limits(&doc, &root_id, &tight_depth),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max: 3,
            ..
        })
    ));
    assert_eq!(
        expand_subtree_with_limits(&doc, &root_id, &DesignLimits::default())
            .expect("default expand_subtree")
            .len(),
        ids.len()
    );
}

#[test]
fn expand_handles_large_file_depth_limit_on_2mb_stack() {
    let build_chain = |node_count: usize| {
        let page_id = NodeId::new("page-1");
        let mut doc = AkDesignDocument {
            name: "DeepChain".to_owned(),
            pages: vec![PageMeta {
                id: page_id.clone(),
                name: "Main".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("d-0")],
            }],
            ..AkDesignDocument::default()
        };
        for i in 0..node_count {
            let id = format!("d-{i}");
            let mut node = make_node(&id, NodeKind::Frame, &id);
            node.parent = if i == 0 {
                Some(page_id.clone())
            } else {
                Some(NodeId::new(format!("d-{}", i - 1)))
            };
            if i + 1 < node_count {
                node.children = vec![NodeId::new(format!("d-{}", i + 1))];
            }
            doc.nodes.insert(node.id.clone(), node);
        }
        doc
    };

    let large = DesignLimits::large_file();
    let max_depth = large.max_ast_depth;
    let at_limit_doc = build_chain(max_depth + 1);
    let over_limit_doc = build_chain(max_depth + 2);
    let deepest_occ = OccurrenceId::new(
        (0..=max_depth)
            .map(|i| format!("d-{i}"))
            .collect::<Vec<_>>()
            .join("/"),
    );

    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let page_id = NodeId::new("page-1");
            let root_id = NodeId::new("d-0");
            let root_occ = OccurrenceId::new("d-0");
            let first_child_occ = OccurrenceId::new("d-0/d-1");

            let scene = expand_scene_with_limits(&at_limit_doc, &page_id, &large)
                .expect("expand_scene at large_file depth ceiling");
            assert_eq!(scene.len(), max_depth + 1);
            assert!(scene.contains_key(&deepest_occ));
            assert_eq!(scene[&root_occ].children, vec![first_child_occ.clone()]);

            let subtree = expand_subtree_with_limits(&at_limit_doc, &root_id, &large)
                .expect("expand_subtree at large_file depth ceiling");
            assert_eq!(subtree.len(), max_depth + 1);
            assert!(subtree.contains_key(&deepest_occ));
            assert_eq!(subtree[&root_occ].children, vec![first_child_occ]);

            assert!(matches!(
                expand_scene_with_limits(&over_limit_doc, &page_id, &large),
                Err(DesignError::LimitExceeded {
                    limit: "MAX_AST_DEPTH",
                    actual,
                    max,
                }) if actual == (max_depth + 1) as u64 && max == max_depth as u64
            ));
            assert!(matches!(
                expand_subtree_with_limits(&over_limit_doc, &root_id, &large),
                Err(DesignError::LimitExceeded {
                    limit: "MAX_AST_DEPTH",
                    actual,
                    max,
                }) if actual == (max_depth + 1) as u64 && max == max_depth as u64
            ));
        })
        .expect("spawn 2MB worker thread")
        .join()
        .expect("2MB worker thread failed");
}
