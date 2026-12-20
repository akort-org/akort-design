use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, Align, AutoLayout, BlendMode, ColorRgba, ConstraintAxis, Constraints,
    CornerRadii, Effect, EffectKind, GridPlacement, InstanceOverride, Justify, LayoutBox,
    LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding, PageMeta,
    Paint, PaintKind, SizingMode, SourceId, Stroke, StrokeWeights, TextData, Transform2D, WireGuid,
};
use akort_design::limits::{MAX_AST_DEPTH, MAX_EXPANDED_INSTANCES, MAX_INSTANCE_DEPTH};
use akort_design::scene::{
    ancestors, disambiguate_source_id, emit_metadata_xml, expand_scene, expand_subtree, find_nodes,
    generate_order_keys, is_valid_order_key, mint_wire_guid, order_key_between, order_key_first,
    slugify_source_id, subtree_ids, validate_tree,
};

fn make_node(id: &str, kind: NodeKind, name: &str) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: SourceId::new(id).ok(),
        kind,
        name: name.to_owned(),
        ..NodeRecord::default()
    }
}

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
fn recursive_instance_variant_override_expansion_and_guards() {
    let mut doc = AkDesignDocument {
        name: "Components".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("screen")],
        }],
        ..AkDesignDocument::default()
    };

    // ComponentSet "button-set" with two variants.
    let mut btn_set = make_node("button-set", NodeKind::ComponentSet, "Button");
    btn_set.children = vec![NodeId::new("btn-sm"), NodeId::new("btn-lg")];

    let mut btn_sm = make_node("btn-sm", NodeKind::Component, "Size=Small");
    btn_sm.parent = Some(NodeId::new("button-set"));
    btn_sm.children = vec![NodeId::new("label-sm")];
    let mut label_sm = make_node("label-sm", NodeKind::Text, "Small Label");
    label_sm.source_id = Some(SourceId::new("label").expect("sid"));
    label_sm.parent = Some(NodeId::new("btn-sm"));
    label_sm.text = Some(TextData {
        content: "Small".to_owned(),
        ..TextData::default()
    });

    let mut btn_lg = make_node("btn-lg", NodeKind::Component, "Size=Large");
    btn_lg.parent = Some(NodeId::new("button-set"));
    btn_lg.children = vec![NodeId::new("label-lg"), NodeId::new("icon-lg")];
    let mut label_lg = make_node("label-lg", NodeKind::Text, "Large Label");
    label_lg.source_id = Some(SourceId::new("label").expect("sid"));
    label_lg.parent = Some(NodeId::new("btn-lg"));
    label_lg.text = Some(TextData {
        content: "Default Large".to_owned(),
        ..TextData::default()
    });
    let mut icon_lg = make_node("icon-lg", NodeKind::Icon, "Icon");
    icon_lg.source_id = Some(SourceId::new("icon").expect("sid"));
    icon_lg.parent = Some(NodeId::new("btn-lg"));
    icon_lg.icon_name = Some("plus".to_owned());

    // Outer component "card" containing an instance of "button-set".
    let mut card = make_node("card", NodeKind::Component, "Card");
    card.children = vec![NodeId::new("card-cta")];
    let mut card_cta = make_node("card-cta", NodeKind::Instance, "CTA");
    card_cta.source_id = Some(SourceId::new("cta").expect("sid"));
    card_cta.parent = Some(NodeId::new("card"));
    card_cta.component_id = Some(NodeId::new("button-set"));
    card_cta.instance_overrides = vec![
        InstanceOverride {
            target_path: "Size".to_owned(),
            value: OverrideValue::Property(serde_json::json!("Large")),
        },
        InstanceOverride {
            target_path: "label".to_owned(),
            value: OverrideValue::Text("Card Default CTA".to_owned()),
        },
        InstanceOverride {
            target_path: "icon".to_owned(),
            value: OverrideValue::Icon("arrow-right".to_owned()),
        },
    ];

    // Screen containing an instance of "card" that overrides nested "cta/label" and hides "cta/icon".
    let mut screen = make_node("screen", NodeKind::Frame, "Screen");
    screen.children = vec![NodeId::new("hero-card")];
    let mut hero_card = make_node("hero-card", NodeKind::Instance, "Hero Card");
    hero_card.parent = Some(NodeId::new("screen"));
    hero_card.component_id = Some(NodeId::new("card"));
    hero_card.instance_overrides = vec![
        InstanceOverride {
            target_path: "cta/label".to_owned(),
            value: OverrideValue::Text("Buy Now".to_owned()),
        },
        InstanceOverride {
            target_path: "cta/icon".to_owned(),
            value: OverrideValue::Visible(false),
        },
        InstanceOverride {
            target_path: "cta".to_owned(),
            value: OverrideValue::Fills(vec![Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.2, 0.4, 0.8, 1.0),
                    token_ref: None,
                },
                ..Paint::default()
            }]),
        },
    ];

    for n in [
        btn_set, btn_sm, label_sm, btn_lg, label_lg, icon_lg, card, card_cta, screen, hero_card,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    let label_occ = OccurrenceId::new("screen/hero-card/card-cta/label-lg");
    let icon_occ = OccurrenceId::new("screen/hero-card/card-cta/icon-lg");
    let cta_occ = OccurrenceId::new("screen/hero-card/card-cta");

    assert_eq!(
        expanded[&label_occ]
            .effective_node
            .text
            .as_ref()
            .expect("text")
            .content,
        "Buy Now"
    );
    assert_eq!(
        expanded[&icon_occ].effective_node.icon_name.as_deref(),
        Some("arrow-right")
    );
    assert!(!expanded[&icon_occ].effective_node.visible);
    assert_eq!(expanded[&cta_occ].component_id, Some(NodeId::new("btn-lg")));
    assert_eq!(expanded[&cta_occ].effective_node.fills.len(), 1);

    // Guard 1: cyclic component instancing rejected.
    let mut cyc_doc = AkDesignDocument::default();
    let mut comp_a = make_node("comp-a", NodeKind::Component, "A");
    comp_a.children = vec![NodeId::new("inst-b")];
    let mut inst_b = make_node("inst-b", NodeKind::Instance, "InstB");
    inst_b.parent = Some(NodeId::new("comp-a"));
    inst_b.component_id = Some(NodeId::new("comp-b"));
    let mut comp_b = make_node("comp-b", NodeKind::Component, "B");
    comp_b.children = vec![NodeId::new("inst-a")];
    let mut inst_a = make_node("inst-a", NodeKind::Instance, "InstA");
    inst_a.parent = Some(NodeId::new("comp-b"));
    inst_a.component_id = Some(NodeId::new("comp-a"));
    let mut top = make_node("top", NodeKind::Instance, "Top");
    top.component_id = Some(NodeId::new("comp-a"));
    for n in [comp_a, inst_b, comp_b, inst_a, top] {
        cyc_doc.nodes.insert(n.id.clone(), n);
    }
    assert!(matches!(
        expand_subtree(&cyc_doc, &NodeId::new("top")),
        Err(DesignError::Validation(_))
    ));

    // Guard 2: MAX_INSTANCE_DEPTH (32) enforced on non-cyclic chain of 34 components.
    let mut deep_doc = AkDesignDocument::default();
    let chain_len = MAX_INSTANCE_DEPTH + 2;
    for i in 0..chain_len {
        let mut comp = make_node(&format!("c-{i}"), NodeKind::Component, &format!("C{i}"));
        if i + 1 < chain_len {
            let inst_id = format!("i-{i}");
            comp.children = vec![NodeId::new(&inst_id)];
            let mut inst = make_node(&inst_id, NodeKind::Instance, &format!("I{i}"));
            inst.parent = Some(comp.id.clone());
            inst.component_id = Some(NodeId::new(format!("c-{}", i + 1)));
            deep_doc.nodes.insert(inst.id.clone(), inst);
        }
        deep_doc.nodes.insert(comp.id.clone(), comp);
    }
    let mut entry = make_node("entry", NodeKind::Instance, "Entry");
    entry.component_id = Some(NodeId::new("c-0"));
    deep_doc.nodes.insert(entry.id.clone(), entry);
    assert!(matches!(
        expand_subtree(&deep_doc, &NodeId::new("entry")),
        Err(DesignError::LimitExceeded {
            limit: "MAX_INSTANCE_DEPTH",
            ..
        })
    ));

    // Guard 3: MAX_EXPANDED_INSTANCES (10_000) enforced via binary fan-out (2^14 > 10_000).
    let mut fan_doc = AkDesignDocument::default();
    for lvl in 0..14usize {
        let mut comp = make_node(&format!("lvl-{lvl}"), NodeKind::Component, "Lvl");
        if lvl + 1 < 14 {
            let left_id = format!("l-{lvl}");
            let right_id = format!("r-{lvl}");
            comp.children = vec![NodeId::new(&left_id), NodeId::new(&right_id)];
            for cid in [left_id, right_id] {
                let mut inst = make_node(&cid, NodeKind::Instance, "Sub");
                inst.parent = Some(comp.id.clone());
                inst.component_id = Some(NodeId::new(format!("lvl-{}", lvl + 1)));
                fan_doc.nodes.insert(inst.id.clone(), inst);
            }
        }
        fan_doc.nodes.insert(comp.id.clone(), comp);
    }
    let mut fan_root = make_node("fan-root", NodeKind::Instance, "FanRoot");
    fan_root.component_id = Some(NodeId::new("lvl-0"));
    fan_doc.nodes.insert(fan_root.id.clone(), fan_root);
    assert!(matches!(
        expand_subtree(&fan_doc, &NodeId::new("fan-root")),
        Err(DesignError::LimitExceeded {
            limit: "MAX_EXPANDED_INSTANCES",
            max,
            ..
        }) if max == MAX_EXPANDED_INSTANCES as u64
    ));
}

#[test]
fn subtree_queries_and_metadata_xml_escaping_and_depth() {
    let mut doc = AkDesignDocument {
        name: "Akort & Co".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("header")],
        }],
        ..AkDesignDocument::default()
    };

    let mut header = make_node("header", NodeKind::Frame, r#"Nav & "Title" <v1> 'ok'"#);
    header.children = vec![NodeId::new("logo"), NodeId::new("title")];
    header.width = 1440.0;
    header.height = 64.0;

    let mut logo = make_node("logo", NodeKind::Icon, "Logo");
    logo.parent = Some(NodeId::new("header"));
    logo.width = 24.0;
    logo.height = 24.0;
    logo.transform = Transform2D {
        m02: 16.0,
        m12: 20.0,
        ..Transform2D::identity()
    };

    let mut title = make_node("title", NodeKind::Text, "Title");
    title.parent = Some(NodeId::new("header"));
    title.visible = false;
    title.children = vec![NodeId::new("nested-badge")];

    let mut badge = make_node("nested-badge", NodeKind::Rectangle, "Badge");
    badge.parent = Some(NodeId::new("title"));
    badge.width = 10.5;
    badge.height = 10.0;

    for n in [header, logo, title, badge] {
        doc.nodes.insert(n.id.clone(), n);
    }

    // Subtree / ancestors / find helpers.
    assert_eq!(
        ancestors(&doc, &NodeId::new("nested-badge")).expect("ancestors"),
        vec![NodeId::new("title"), NodeId::new("header")]
    );
    assert_eq!(
        subtree_ids(&doc, &NodeId::new("header")).expect("subtree"),
        vec![
            NodeId::new("header"),
            NodeId::new("logo"),
            NodeId::new("title"),
            NodeId::new("nested-badge"),
        ]
    );
    let icons = find_nodes(&doc, Some(&NodeId::new("header")), |n| {
        n.kind == NodeKind::Icon
    })
    .expect("find icons");
    assert_eq!(icons, vec![NodeId::new("logo")]);

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("header"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 64.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("header/title"),
        LayoutBox {
            x: 48.0,
            y: 18.5,
            width: 200.0,
            height: 28.0,
            ..LayoutBox::default()
        },
    );

    // Full subtree XML from `header`.
    let xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("header")), None).expect("emit xml");
    assert!(
        xml.contains(
            r#"<frame id="header" name="Nav &amp; &quot;Title&quot; &lt;v1&gt; &apos;ok&apos;" x="0" y="0" width="1440" height="64">"#
        ),
        "unexpected header xml:\n{xml}"
    );
    assert!(
        !xml.contains("&amp;amp;"),
        "XML must not double-escape entities:\n{xml}"
    );
    assert!(
        xml.contains(r#"<icon id="logo" name="Logo" x="16" y="20" width="24" height="24"/>"#),
        "unexpected logo xml:\n{xml}"
    );
    assert!(
        xml.contains(r#"<text id="title" name="Title" x="48" y="18.5" width="200" height="28" visible="false">"#),
        "unexpected title xml:\n{xml}"
    );
    assert!(
        xml.contains(
            r#"<rect id="nested-badge" name="Badge" x="0" y="0" width="10.5" height="10"/>"#
        ),
        "unexpected badge xml:\n{xml}"
    );

    // Depth-bounded XML (max_depth = 0 emits only root as empty element).
    let xml_d0 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("header")), Some(0))
        .expect("emit xml depth 0");
    assert!(!xml_d0.contains("logo"));
    assert!(!xml_d0.contains("title"));
    assert!(xml_d0.ends_with("/>"));

    // Depth-bounded XML (max_depth = 1 includes immediate children but omits grandchildren).
    let xml_d1 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("header")), Some(1))
        .expect("emit xml depth 1");
    assert!(xml_d1.contains(r#"id="logo""#));
    assert!(xml_d1.contains(r#"id="title""#));
    assert!(!xml_d1.contains("nested-badge"));

    // Document-root XML with escaping on document name.
    let doc_xml = emit_metadata_xml(&doc, &layout, None, Some(2)).expect("emit doc xml");
    assert!(doc_xml.contains(r#"<document name="Akort &amp; Co">"#));
    assert!(doc_xml.contains(r#"<page id="page-1" name="Main">"#));
    assert!(doc_xml.contains(r#"<frame id="header""#));
    assert!(!doc_xml.contains(r#"id="logo""#));

    // Missing root returns NotFound.
    assert!(matches!(
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("does-not-exist")), None),
        Err(DesignError::NotFound(_))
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
    });
    inst_inherit.constraints = Constraints {
        horizontal: ConstraintAxis::Stretch,
        vertical: ConstraintAxis::Max,
    };
    inst_inherit.rotation = 15.0;
    inst_inherit.opacity = 0.75;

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
fn slot_fill_substitution_unfilled_filled_nested_and_empty_default() {
    let mut modal = make_node("modal-comp", NodeKind::Component, "Modal");
    modal.children = vec![NodeId::new("header-def"), NodeId::new("body-wrap")];

    let mut header_def = make_node("header-def", NodeKind::Text, "Default Header");
    header_def.parent = Some(NodeId::new("modal-comp"));
    header_def.slot_name = Some("header".to_owned());

    let mut body_wrap = make_node("body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("modal-comp"));
    body_wrap.children = vec![NodeId::new("body-def-1"), NodeId::new("body-def-2")];

    let mut body_def_1 = make_node("body-def-1", NodeKind::Text, "Default Body 1");
    body_def_1.parent = Some(NodeId::new("body-wrap"));
    body_def_1.slot_name = Some("body".to_owned());

    let mut body_def_2 = make_node("body-def-2", NodeKind::Text, "Default Body 2");
    body_def_2.parent = Some(NodeId::new("body-wrap"));
    body_def_2.slot_name = Some("body".to_owned());

    let mut modal_unfilled = make_node("modal-unfilled", NodeKind::Instance, "Unfilled");
    modal_unfilled.parent = Some(NodeId::new("page-1"));
    modal_unfilled.component_id = Some(NodeId::new("modal-comp"));

    let mut modal_filled = make_node("modal-filled", NodeKind::Instance, "Filled");
    modal_filled.parent = Some(NodeId::new("page-1"));
    modal_filled.component_id = Some(NodeId::new("modal-comp"));
    modal_filled.children = vec![
        NodeId::new("fill-b1"),
        NodeId::new("fill-b2"),
        NodeId::new("fill-b1"),
        NodeId::new("fill-footer"),
    ];

    let mut fill_b1 = make_node("fill-b1", NodeKind::Text, "Custom Body 1");
    fill_b1.parent = Some(NodeId::new("modal-filled"));
    fill_b1.slot_name = Some("body".to_owned());

    let mut fill_b2 = make_node("fill-b2", NodeKind::Text, "Custom Body 2");
    fill_b2.parent = Some(NodeId::new("modal-filled"));
    fill_b2.slot_name = Some("body".to_owned());

    let mut fill_footer = make_node("fill-footer", NodeKind::Text, "Custom Footer");
    fill_footer.parent = Some(NodeId::new("modal-filled"));
    fill_footer.slot_name = Some("footer".to_owned());

    let mut doc = AkDesignDocument {
        name: "Slots".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("modal-unfilled"), NodeId::new("modal-filled")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        modal,
        header_def,
        body_wrap,
        body_def_1,
        body_def_2,
        modal_unfilled,
        modal_filled,
        fill_b1,
        fill_b2,
        fill_footer,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");

    assert_eq!(
        expanded[&OccurrenceId::new("modal-unfilled/body-wrap")].children,
        vec![
            OccurrenceId::new("modal-unfilled/body-wrap/body-def-1"),
            OccurrenceId::new("modal-unfilled/body-wrap/body-def-2"),
        ]
    );

    assert!(expanded.contains_key(&OccurrenceId::new("modal-filled/header-def")));
    assert!(!expanded.contains_key(&OccurrenceId::new("modal-filled/body-wrap/body-def-1")));
    assert!(!expanded.contains_key(&OccurrenceId::new("modal-filled/body-wrap/body-def-2")));
    assert_eq!(
        expanded[&OccurrenceId::new("modal-filled/body-wrap")].children,
        vec![
            OccurrenceId::new("modal-filled/body-wrap/fill-b1"),
            OccurrenceId::new("modal-filled/body-wrap/fill-b2"),
            OccurrenceId::new("modal-filled/body-wrap/fill-b1#2"),
        ]
    );
    assert_eq!(
        expanded[&OccurrenceId::new("modal-filled")].children,
        vec![
            OccurrenceId::new("modal-filled/header-def"),
            OccurrenceId::new("modal-filled/body-wrap"),
            OccurrenceId::new("modal-filled/fill-footer"),
        ]
    );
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
fn validate_tree_rejects_duplicate_pages_shared_roots_and_invalid_instances() {
    let mut doc = AkDesignDocument {
        name: "Invariants".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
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
fn metadata_xml_strips_invalid_xml10_control_chars() {
    let mut node = make_node(
        "ctrl-node",
        NodeKind::Text,
        "Hello\u{0000}\u{0007}\u{000B}\u{001F}\u{FFFE} World\tOK",
    );
    node.parent = Some(NodeId::new("page-1"));
    let mut doc = AkDesignDocument {
        name: "Doc\u{0000}\u{0007}Title\u{000B}\u{001F}".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Page\u{0001}One".to_owned(),
            background: None,
            root_children: vec![NodeId::new("ctrl-node")],
        }],
        ..AkDesignDocument::default()
    };
    doc.nodes.insert(node.id.clone(), node);

    let xml = emit_metadata_xml(&doc, &BTreeMap::new(), None, None).expect("emit xml");
    for bad in [
        '\u{0000}', '\u{0001}', '\u{0007}', '\u{000B}', '\u{001F}', '\u{FFFE}',
    ] {
        assert!(!xml.contains(bad), "disallowed XML char {bad:?} in:\n{xml}");
    }
    assert!(xml.contains(r#"<document name="DocTitle">"#), "xml:\n{xml}");
    assert!(
        xml.contains(r#"<page id="page-1" name="PageOne">"#),
        "xml:\n{xml}"
    );
    assert!(
        xml.contains("name=\"Hello World\tOK\""),
        "expected preserved valid chars in:\n{xml}"
    );
    roxmltree::Document::parse(&xml).expect("sanitized XML must be well-formed XML 1.0");
}

#[test]
fn metadata_xml_resolves_nested_selection_occurrence_path() {
    let mut header = make_node("header", NodeKind::Frame, "Header");
    header.parent = Some(NodeId::new("page-1"));
    header.children = vec![NodeId::new("title")];

    let mut title = make_node("title", NodeKind::Text, "Title");
    title.parent = Some(NodeId::new("header"));
    title.children = vec![NodeId::new("nested-badge")];

    let mut badge = make_node("nested-badge", NodeKind::Rectangle, "Badge");
    badge.parent = Some(NodeId::new("title"));

    let orphan_leaf = make_node("orphan-leaf", NodeKind::Rectangle, "Orphan");

    let mut doc = AkDesignDocument {
        name: "NestedXml".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("header")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [header, title, badge, orphan_leaf] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("header/title"),
        LayoutBox {
            x: 48.0,
            y: 18.5,
            width: 200.0,
            height: 28.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("header/title/nested-badge"),
        LayoutBox {
            x: 256.0,
            y: 20.0,
            width: 12.0,
            height: 12.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("expanded-host/orphan-leaf"),
        LayoutBox {
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
            ..LayoutBox::default()
        },
    );

    let xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("title")), None).expect("emit xml");
    assert!(
        xml.contains(r#"<text id="title" name="Title" x="48" y="18.5" width="200" height="28">"#),
        "expected computed layout bounds for nested title:\n{xml}"
    );
    assert!(
        xml.contains(
            r#"<rect id="nested-badge" name="Badge" x="256" y="20" width="12" height="12"/>"#
        ),
        "expected computed layout bounds for nested badge:\n{xml}"
    );

    let orphan_xml = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("orphan-leaf")), None)
        .expect("emit orphan xml");
    assert!(
        orphan_xml.contains(
            r#"<rect id="orphan-leaf" name="Orphan" x="10" y="20" width="30" height="40"/>"#
        ),
        "expected suffix fallback layout bounds:\n{orphan_xml}"
    );
}

#[test]
fn explicit_empty_slot_override_suppresses_default_and_ignores_variant_matching() {
    let mut modal_set = make_node("modal-set", NodeKind::ComponentSet, "ModalSet");
    modal_set.children = vec![NodeId::new("modal-sm"), NodeId::new("modal-lg")];

    let mut modal_sm = make_node("modal-sm", NodeKind::Component, "slot:body=Small");
    modal_sm.parent = Some(NodeId::new("modal-set"));

    let mut modal_lg = make_node("modal-lg", NodeKind::Component, "slot:body=Large");
    modal_lg.parent = Some(NodeId::new("modal-set"));
    modal_lg.children = vec![NodeId::new("header-def"), NodeId::new("body-wrap")];

    let mut header_def = make_node("header-def", NodeKind::Text, "Default Header");
    header_def.parent = Some(NodeId::new("modal-lg"));
    header_def.slot_name = Some("header".to_owned());

    let mut body_wrap = make_node("body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("modal-lg"));
    body_wrap.children = vec![NodeId::new("body-def-1"), NodeId::new("body-def-2")];

    let mut body_def_1 = make_node("body-def-1", NodeKind::Text, "Default Body 1");
    body_def_1.parent = Some(NodeId::new("body-wrap"));
    body_def_1.slot_name = Some("body".to_owned());

    let mut body_def_2 = make_node("body-def-2", NodeKind::Text, "Default Body 2");
    body_def_2.parent = Some(NodeId::new("body-wrap"));
    body_def_2.slot_name = Some("body".to_owned());

    let mut modal_cleared = make_node("modal-cleared", NodeKind::Instance, "Cleared");
    modal_cleared.parent = Some(NodeId::new("page-1"));
    modal_cleared.component_id = Some(NodeId::new("modal-set"));
    modal_cleared.instance_overrides = vec![
        InstanceOverride {
            target_path: "slot:body".to_owned(),
            value: OverrideValue::Property(serde_json::json!("Large")),
        },
        InstanceOverride {
            target_path: "__akort_empty_slot__:body".to_owned(),
            value: OverrideValue::Property(serde_json::Value::Array(Vec::new())),
        },
    ];

    let mut doc = AkDesignDocument {
        name: "EmptySlot".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("modal-cleared")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        modal_set,
        modal_sm,
        modal_lg,
        header_def,
        body_wrap,
        body_def_1,
        body_def_2,
        modal_cleared,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    assert_eq!(
        expanded[&OccurrenceId::new("modal-cleared")].component_id,
        Some(NodeId::new("modal-lg"))
    );
    assert!(expanded.contains_key(&OccurrenceId::new("modal-cleared/header-def")));
    assert!(!expanded.contains_key(&OccurrenceId::new("modal-cleared/body-wrap/body-def-1")));
    assert!(!expanded.contains_key(&OccurrenceId::new("modal-cleared/body-wrap/body-def-2")));
    assert!(
        expanded[&OccurrenceId::new("modal-cleared/body-wrap")]
            .children
            .is_empty()
    );
}

#[test]
fn metadata_xml_resolves_nested_slot_fill_and_child_expanded_paths() {
    let mut instance = make_node("instance", NodeKind::Instance, "Instance");
    instance.parent = Some(NodeId::new("page-1"));
    instance.children = vec![NodeId::new("fill")];

    let mut fill = make_node("fill", NodeKind::Frame, "Fill");
    fill.parent = Some(NodeId::new("instance"));
    fill.slot_name = Some("body".to_owned());
    fill.children = vec![NodeId::new("fill-badge")];

    let mut fill_badge = make_node("fill-badge", NodeKind::Rectangle, "FillBadge");
    fill_badge.parent = Some(NodeId::new("fill"));

    let mut doc = AkDesignDocument {
        name: "NestedSlotXml".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("instance")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [instance, fill, fill_badge] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("other/body/fill"),
        LayoutBox {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("instance/body/fill"),
        LayoutBox {
            x: 24.0,
            y: 60.0,
            width: 280.0,
            height: 96.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("instance/body/fill/fill-badge"),
        LayoutBox {
            x: 40.0,
            y: 72.0,
            width: 16.0,
            height: 16.0,
            ..LayoutBox::default()
        },
    );

    let fill_xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("fill")), None).expect("emit fill xml");
    assert!(
        fill_xml.contains(r#"<frame id="fill" name="Fill" x="24" y="60" width="280" height="96">"#),
        "expected expanded slot fill bounds:\n{fill_xml}"
    );
    assert!(
        fill_xml.contains(
            r#"<rect id="fill-badge" name="FillBadge" x="40" y="72" width="16" height="16"/>"#
        ),
        "expected expanded slot fill child bounds:\n{fill_xml}"
    );

    let inst_xml = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("instance")), None)
        .expect("emit instance xml");
    assert!(
        inst_xml.contains(r#"<frame id="fill" name="Fill" x="24" y="60" width="280" height="96">"#),
        "expected instance subtree fill bounds:\n{inst_xml}"
    );
    assert!(
        inst_xml.contains(
            r#"<rect id="fill-badge" name="FillBadge" x="40" y="72" width="16" height="16"/>"#
        ),
        "expected instance subtree fill-badge bounds:\n{inst_xml}"
    );
}

#[test]
fn slot_anchor_places_empty_slot_fills_inside_nested_frame_at_fractional_position() {
    use akort_design::scene::tree::slot_anchor_override;

    let mut comp = make_node("modal-comp", NodeKind::Component, "Modal");
    comp.children = vec![NodeId::new("body-wrap")];

    let mut body_wrap = make_node("body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("modal-comp"));
    body_wrap.children = vec![NodeId::new("before"), NodeId::new("after")];
    body_wrap.instance_overrides = vec![slot_anchor_override("body", "P")];

    let mut before = make_node("before", NodeKind::Text, "Before");
    before.parent = Some(NodeId::new("body-wrap"));
    before.order_key = "H".to_owned();

    let mut after = make_node("after", NodeKind::Text, "After");
    after.parent = Some(NodeId::new("body-wrap"));
    after.order_key = "X".to_owned();

    let mut inst_filled = make_node("inst", NodeKind::Instance, "Filled");
    inst_filled.parent = Some(NodeId::new("page-1"));
    inst_filled.component_id = Some(NodeId::new("modal-comp"));
    inst_filled.children = vec![NodeId::new("fill-1"), NodeId::new("fill-2")];

    let mut fill_1 = make_node("fill-1", NodeKind::Text, "Fill 1");
    fill_1.parent = Some(NodeId::new("inst"));
    fill_1.slot_name = Some("body".to_owned());

    let mut fill_2 = make_node("fill-2", NodeKind::Text, "Fill 2");
    fill_2.parent = Some(NodeId::new("inst"));
    fill_2.slot_name = Some("body".to_owned());

    let mut inst_unfilled = make_node("inst-unfilled", NodeKind::Instance, "Unfilled");
    inst_unfilled.parent = Some(NodeId::new("page-1"));
    inst_unfilled.component_id = Some(NodeId::new("modal-comp"));

    let mut inst_cleared = make_node("inst-cleared", NodeKind::Instance, "Cleared");
    inst_cleared.parent = Some(NodeId::new("page-1"));
    inst_cleared.component_id = Some(NodeId::new("modal-comp"));
    inst_cleared.instance_overrides = vec![InstanceOverride {
        target_path: "__akort_empty_slot__:body".to_owned(),
        value: OverrideValue::Property(serde_json::Value::Array(Vec::new())),
    }];

    let mut doc = AkDesignDocument {
        name: "SlotAnchor".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![
                NodeId::new("inst"),
                NodeId::new("inst-unfilled"),
                NodeId::new("inst-cleared"),
            ],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        comp,
        body_wrap,
        before,
        after,
        inst_filled,
        fill_1,
        fill_2,
        inst_unfilled,
        inst_cleared,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");

    assert_eq!(
        expanded[&OccurrenceId::new("inst")].children,
        vec![OccurrenceId::new("inst/body-wrap")],
        "filled slot children must not be appended to the instance root"
    );
    assert_eq!(
        expanded[&OccurrenceId::new("inst/body-wrap")].children,
        vec![
            OccurrenceId::new("inst/body-wrap/before"),
            OccurrenceId::new("inst/body-wrap/fill-1"),
            OccurrenceId::new("inst/body-wrap/fill-2"),
            OccurrenceId::new("inst/body-wrap/after"),
        ]
    );

    assert_eq!(
        expanded[&OccurrenceId::new("inst-unfilled")].children,
        vec![OccurrenceId::new("inst-unfilled/body-wrap")]
    );
    assert_eq!(
        expanded[&OccurrenceId::new("inst-unfilled/body-wrap")].children,
        vec![
            OccurrenceId::new("inst-unfilled/body-wrap/before"),
            OccurrenceId::new("inst-unfilled/body-wrap/after"),
        ]
    );

    assert_eq!(
        expanded[&OccurrenceId::new("inst-cleared")].children,
        vec![OccurrenceId::new("inst-cleared/body-wrap")]
    );
    assert_eq!(
        expanded[&OccurrenceId::new("inst-cleared/body-wrap")].children,
        vec![
            OccurrenceId::new("inst-cleared/body-wrap/before"),
            OccurrenceId::new("inst-cleared/body-wrap/after"),
        ]
    );
}

#[test]
fn repeated_empty_slot_anchor_across_sibling_containers_expands_once() {
    use akort_design::scene::tree::slot_anchor_override;

    let mut comp = make_node("comp", NodeKind::Component, "Comp");
    comp.children = vec![NodeId::new("first-wrap"), NodeId::new("second-wrap")];

    let mut first_wrap = make_node("first-wrap", NodeKind::Frame, "FirstWrap");
    first_wrap.parent = Some(NodeId::new("comp"));
    first_wrap.children = vec![NodeId::new("before-1"), NodeId::new("after-1")];
    first_wrap.instance_overrides = vec![
        slot_anchor_override("body", "P"),
        slot_anchor_override("footer", ""),
    ];

    let mut before_1 = make_node("before-1", NodeKind::Text, "Before 1");
    before_1.parent = Some(NodeId::new("first-wrap"));
    before_1.order_key = "H".to_owned();

    let mut after_1 = make_node("after-1", NodeKind::Text, "After 1");
    after_1.parent = Some(NodeId::new("first-wrap"));
    after_1.order_key = "X".to_owned();

    let mut second_wrap = make_node("second-wrap", NodeKind::Frame, "SecondWrap");
    second_wrap.parent = Some(NodeId::new("comp"));
    second_wrap.children = vec![NodeId::new("before-2"), NodeId::new("after-2")];
    second_wrap.instance_overrides = vec![
        slot_anchor_override("body", "P"),
        slot_anchor_override("footer", ""),
    ];

    let mut before_2 = make_node("before-2", NodeKind::Text, "Before 2");
    before_2.parent = Some(NodeId::new("second-wrap"));
    before_2.order_key = "H".to_owned();

    let mut after_2 = make_node("after-2", NodeKind::Text, "After 2");
    after_2.parent = Some(NodeId::new("second-wrap"));
    after_2.order_key = "X".to_owned();

    let mut inst = make_node("inst", NodeKind::Instance, "Inst");
    inst.parent = Some(NodeId::new("page-1"));
    inst.component_id = Some(NodeId::new("comp"));
    inst.children = vec![NodeId::new("fill-body"), NodeId::new("fill-footer")];

    let mut fill_body = make_node("fill-body", NodeKind::Text, "Body Fill");
    fill_body.parent = Some(NodeId::new("inst"));
    fill_body.slot_name = Some("body".to_owned());

    let mut fill_footer = make_node("fill-footer", NodeKind::Text, "Footer Fill");
    fill_footer.parent = Some(NodeId::new("inst"));
    fill_footer.slot_name = Some("footer".to_owned());

    let mut doc = AkDesignDocument {
        name: "RepeatedAnchor".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("inst")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        comp,
        first_wrap,
        before_1,
        after_1,
        second_wrap,
        before_2,
        after_2,
        inst,
        fill_body,
        fill_footer,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");

    assert_eq!(
        expanded[&OccurrenceId::new("inst")].children,
        vec![
            OccurrenceId::new("inst/first-wrap"),
            OccurrenceId::new("inst/second-wrap"),
        ]
    );
    assert_eq!(
        expanded[&OccurrenceId::new("inst/first-wrap")].children,
        vec![
            OccurrenceId::new("inst/first-wrap/before-1"),
            OccurrenceId::new("inst/first-wrap/fill-body"),
            OccurrenceId::new("inst/first-wrap/after-1"),
            OccurrenceId::new("inst/first-wrap/fill-footer"),
        ]
    );
    assert_eq!(
        expanded[&OccurrenceId::new("inst/second-wrap")].children,
        vec![
            OccurrenceId::new("inst/second-wrap/before-2"),
            OccurrenceId::new("inst/second-wrap/after-2"),
        ]
    );
    assert!(!expanded.contains_key(&OccurrenceId::new("inst/second-wrap/fill-body")));
    assert!(!expanded.contains_key(&OccurrenceId::new("inst/second-wrap/fill-footer")));
}

#[test]
fn instance_inherits_root_style_refs_and_variable_bindings_unless_fills_overridden() {
    let override_fill = Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.1, 0.2, 0.3, 1.0),
            token_ref: None,
        },
        ..Paint::default()
    };

    let mut comp = make_node("comp-card", NodeKind::Component, "Card");
    comp.style_refs
        .insert("fills".to_owned(), "surface.card".to_owned());
    comp.style_refs
        .insert("effect".to_owned(), "elevation.md".to_owned());
    comp.variable_bindings
        .fields
        .insert("fills[0]".to_owned(), "color.surface".to_owned());
    comp.variable_bindings
        .fields
        .insert("fill".to_owned(), "color.surface".to_owned());
    comp.variable_bindings
        .fields
        .insert("corner_radii".to_owned(), "radius.md".to_owned());

    let mut inst_inherit = make_node("inst-inherit", NodeKind::Instance, "Inherited");
    inst_inherit.parent = Some(NodeId::new("page-1"));
    inst_inherit.component_id = Some(NodeId::new("comp-card"));

    let mut inst_direct_fill = make_node("inst-direct-fill", NodeKind::Instance, "DirectFill");
    inst_direct_fill.parent = Some(NodeId::new("page-1"));
    inst_direct_fill.component_id = Some(NodeId::new("comp-card"));
    inst_direct_fill.fills = vec![override_fill.clone()];
    inst_direct_fill
        .style_refs
        .insert("effect".to_owned(), "elevation.lg".to_owned());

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
        value: OverrideValue::Fills(vec![override_fill.clone()]),
    }];

    let mut doc = AkDesignDocument {
        name: "InheritStylesAndBindings".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![
                NodeId::new("inst-inherit"),
                NodeId::new("inst-direct-fill"),
                NodeId::new("outer-inst"),
            ],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        comp,
        inst_inherit,
        inst_direct_fill,
        outer_comp,
        inner_inst,
        outer_inst,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");

    let eff_inherit = &expanded[&OccurrenceId::new("inst-inherit")].effective_node;
    assert_eq!(
        eff_inherit.style_refs.get("fills").map(String::as_str),
        Some("surface.card")
    );
    assert_eq!(
        eff_inherit.style_refs.get("effect").map(String::as_str),
        Some("elevation.md")
    );
    assert_eq!(
        eff_inherit
            .variable_bindings
            .fields
            .get("fills[0]")
            .map(String::as_str),
        Some("color.surface")
    );
    assert_eq!(
        eff_inherit
            .variable_bindings
            .fields
            .get("fill")
            .map(String::as_str),
        Some("color.surface")
    );
    assert_eq!(
        eff_inherit
            .variable_bindings
            .fields
            .get("corner_radii")
            .map(String::as_str),
        Some("radius.md")
    );

    let eff_direct = &expanded[&OccurrenceId::new("inst-direct-fill")].effective_node;
    assert_eq!(eff_direct.fills, vec![override_fill.clone()]);
    assert!(!eff_direct.style_refs.contains_key("fills"));
    assert_eq!(
        eff_direct.style_refs.get("effect").map(String::as_str),
        Some("elevation.lg")
    );
    assert!(!eff_direct.variable_bindings.fields.contains_key("fills[0]"));
    assert!(!eff_direct.variable_bindings.fields.contains_key("fill"));
    assert_eq!(
        eff_direct
            .variable_bindings
            .fields
            .get("corner_radii")
            .map(String::as_str),
        Some("radius.md")
    );

    let eff_overridden = &expanded[&OccurrenceId::new("outer-inst/inner-inst")].effective_node;
    assert_eq!(eff_overridden.fills, vec![override_fill]);
    assert!(!eff_overridden.style_refs.contains_key("fills"));
    assert_eq!(
        eff_overridden.style_refs.get("effect").map(String::as_str),
        Some("elevation.md")
    );
    assert!(
        !eff_overridden
            .variable_bindings
            .fields
            .contains_key("fills[0]")
    );
    assert!(!eff_overridden.variable_bindings.fields.contains_key("fill"));
    assert_eq!(
        eff_overridden
            .variable_bindings
            .fields
            .get("corner_radii")
            .map(String::as_str),
        Some("radius.md")
    );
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
fn untagged_instance_children_are_expanded_and_dangling_children_error() {
    let mut comp = make_node("comp", NodeKind::Component, "Comp");
    comp.children = vec![NodeId::new("comp-title"), NodeId::new("body-wrap")];

    let mut comp_title = make_node("comp-title", NodeKind::Text, "Title");
    comp_title.parent = Some(NodeId::new("comp"));

    let mut body_wrap = make_node("body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("comp"));
    body_wrap.children = vec![NodeId::new("body-def")];

    let mut body_def = make_node("body-def", NodeKind::Text, "DefaultBody");
    body_def.parent = Some(NodeId::new("body-wrap"));
    body_def.slot_name = Some("body".to_owned());

    let mut inst = make_node("inst", NodeKind::Instance, "Inst");
    inst.parent = Some(NodeId::new("page-1"));
    inst.component_id = Some(NodeId::new("comp"));
    inst.children = vec![
        NodeId::new("extra-before"),
        NodeId::new("body-fill"),
        NodeId::new("extra-after"),
        NodeId::new("unconsumed-fill"),
    ];

    let mut extra_before = make_node("extra-before", NodeKind::Rectangle, "ExtraBefore");
    extra_before.parent = Some(NodeId::new("inst"));

    let mut body_fill = make_node("body-fill", NodeKind::Text, "BodyFill");
    body_fill.parent = Some(NodeId::new("inst"));
    body_fill.slot_name = Some("body".to_owned());

    let mut extra_after = make_node("extra-after", NodeKind::Icon, "ExtraAfter");
    extra_after.parent = Some(NodeId::new("inst"));

    let mut unconsumed_fill = make_node("unconsumed-fill", NodeKind::Text, "FooterFill");
    unconsumed_fill.parent = Some(NodeId::new("inst"));
    unconsumed_fill.slot_name = Some("footer".to_owned());

    let mut doc = AkDesignDocument {
        name: "UntaggedInstChildren".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("inst")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        comp,
        comp_title,
        body_wrap,
        body_def,
        inst,
        extra_before,
        body_fill,
        extra_after,
        unconsumed_fill,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    assert_eq!(
        expanded[&OccurrenceId::new("inst/body-wrap")].children,
        vec![OccurrenceId::new("inst/body-wrap/body-fill")]
    );
    assert_eq!(
        expanded[&OccurrenceId::new("inst")].children,
        vec![
            OccurrenceId::new("inst/comp-title"),
            OccurrenceId::new("inst/body-wrap"),
            OccurrenceId::new("inst/extra-before"),
            OccurrenceId::new("inst/extra-after"),
            OccurrenceId::new("inst/unconsumed-fill"),
        ]
    );

    let mut dangling_doc = doc;
    dangling_doc
        .nodes
        .get_mut(&NodeId::new("inst"))
        .expect("inst")
        .children
        .push(NodeId::new("missing-child"));
    assert!(matches!(
        expand_scene(&dangling_doc, &NodeId::new("page-1")),
        Err(DesignError::NotFound(_))
    ));
    assert!(matches!(
        expand_subtree(&dangling_doc, &NodeId::new("inst")),
        Err(DesignError::NotFound(_))
    ));
}

#[test]
fn metadata_xml_expands_instances_slots_untagged_overrides_and_respects_max_depth() {
    let mut btn_comp = make_node("btn-comp", NodeKind::Component, "Button");
    btn_comp.children = vec![NodeId::new("btn-label")];

    let mut btn_label = make_node("btn-label", NodeKind::Text, "BtnLabel");
    btn_label.parent = Some(NodeId::new("btn-comp"));

    let mut card_comp = make_node("card-comp", NodeKind::Component, "Card");
    card_comp.children = vec![
        NodeId::new("title"),
        NodeId::new("cta-inst"),
        NodeId::new("body-wrap"),
    ];

    let mut title = make_node("title", NodeKind::Text, "Title");
    title.parent = Some(NodeId::new("card-comp"));
    title.transform = Transform2D {
        m02: 5.0,
        m12: 6.0,
        ..Transform2D::identity()
    };
    title.width = 77.0;
    title.height = 19.0;

    let mut cta_inst = make_node("cta-inst", NodeKind::Instance, "CTA");
    cta_inst.parent = Some(NodeId::new("card-comp"));
    cta_inst.component_id = Some(NodeId::new("btn-comp"));

    let mut body_wrap = make_node("body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("card-comp"));
    body_wrap.children = vec![NodeId::new("body-def")];

    let mut body_def = make_node("body-def", NodeKind::Text, "DefaultBody");
    body_def.parent = Some(NodeId::new("body-wrap"));
    body_def.slot_name = Some("body".to_owned());

    let mut screen = make_node("screen", NodeKind::Frame, "Screen");
    screen.parent = Some(NodeId::new("page-1"));
    screen.children = vec![
        NodeId::new("inst-a"),
        NodeId::new("inst-b"),
        NodeId::new("inst-c"),
    ];

    let mut inst_a = make_node("inst-a", NodeKind::Instance, "CardA");
    inst_a.parent = Some(NodeId::new("screen"));
    inst_a.component_id = Some(NodeId::new("card-comp"));
    inst_a.children = vec![NodeId::new("fill-a"), NodeId::new("extra-a")];
    inst_a.instance_overrides = vec![InstanceOverride {
        target_path: "title".to_owned(),
        value: OverrideValue::Visible(false),
    }];

    let mut fill_a = make_node("fill-a", NodeKind::Text, "FillA");
    fill_a.parent = Some(NodeId::new("inst-a"));
    fill_a.slot_name = Some("body".to_owned());

    let mut extra_a = make_node("extra-a", NodeKind::Rectangle, "ExtraA");
    extra_a.parent = Some(NodeId::new("inst-a"));

    let mut inst_b = make_node("inst-b", NodeKind::Instance, "CardB");
    inst_b.parent = Some(NodeId::new("screen"));
    inst_b.component_id = Some(NodeId::new("card-comp"));

    let mut inst_c = make_node("inst-c", NodeKind::Instance, "CardC");
    inst_c.parent = Some(NodeId::new("screen"));
    inst_c.component_id = Some(NodeId::new("card-comp"));

    let mut doc = AkDesignDocument {
        name: "ExpandedXml".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            root_children: vec![NodeId::new("screen")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        btn_comp, btn_label, card_comp, title, cta_inst, body_wrap, body_def, screen, inst_a,
        fill_a, extra_a, inst_b, inst_c,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let make_box = |x, y, width, height| LayoutBox {
        x,
        y,
        width,
        height,
        ..LayoutBox::default()
    };
    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("screen/inst-a"),
        make_box(10.0, 20.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/title"),
        make_box(20.0, 30.0, 100.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/cta-inst/btn-label"),
        make_box(25.0, 60.0, 80.0, 18.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/body-wrap/fill-a"),
        make_box(20.0, 85.0, 200.0, 24.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/extra-a"),
        make_box(20.0, 110.0, 40.0, 10.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b"),
        make_box(400.0, 20.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b/title"),
        make_box(410.0, 30.0, 120.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b/cta-inst/btn-label"),
        make_box(415.0, 60.0, 90.0, 18.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b/body-wrap/body-def"),
        make_box(410.0, 85.0, 180.0, 24.0),
    );

    let xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("screen")), None).expect("emit xml");
    roxmltree::Document::parse(&xml).expect("expanded metadata XML must be well-formed");

    for expected in [
        r#"<instance id="inst-a" name="CardA" x="10" y="20" width="300" height="120">"#,
        r#"<text id="screen/inst-a/title" name="Title" x="20" y="30" width="100" height="20" visible="false"/>"#,
        r#"<text id="screen/inst-a/cta-inst/btn-label" name="BtnLabel" x="25" y="60" width="80" height="18"/>"#,
        r#"<text id="screen/inst-a/body-wrap/fill-a" name="FillA" x="20" y="85" width="200" height="24"/>"#,
        r#"<rect id="screen/inst-a/extra-a" name="ExtraA" x="20" y="110" width="40" height="10"/>"#,
        r#"<instance id="inst-b" name="CardB" x="400" y="20" width="300" height="120">"#,
        r#"<text id="screen/inst-b/title" name="Title" x="410" y="30" width="120" height="20"/>"#,
        r#"<text id="screen/inst-b/cta-inst/btn-label" name="BtnLabel" x="415" y="60" width="90" height="18"/>"#,
        r#"<text id="screen/inst-b/body-wrap/body-def" name="DefaultBody" x="410" y="85" width="180" height="24"/>"#,
        r#"<text id="screen/inst-c/title" name="Title" x="5" y="6" width="77" height="19"/>"#,
    ] {
        assert!(xml.contains(expected), "missing `{expected}` in:\n{xml}");
    }
    assert!(
        !xml.contains("screen/inst-a/body-wrap/body-def"),
        "replaced slot default must not appear in inst-a:\n{xml}"
    );

    let xml_d0 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("inst-a")), Some(0))
        .expect("emit inst-a depth 0");
    assert!(xml_d0.contains(r#"id="inst-a""#), "xml:\n{xml_d0}");
    assert!(xml_d0.ends_with("/>"), "xml:\n{xml_d0}");
    for forbidden in ["title", "cta-inst", "body-wrap", "extra-a"] {
        assert!(
            !xml_d0.contains(forbidden),
            "depth 0 must omit `{forbidden}`:\n{xml_d0}"
        );
    }

    let xml_d1 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("inst-a")), Some(1))
        .expect("emit inst-a depth 1");
    for expected in [
        r#"id="screen/inst-a/title""#,
        r#"id="screen/inst-a/cta-inst""#,
        r#"id="screen/inst-a/body-wrap""#,
        r#"id="screen/inst-a/extra-a""#,
    ] {
        assert!(
            xml_d1.contains(expected),
            "missing `{expected}` at depth 1:\n{xml_d1}"
        );
    }
    for forbidden in ["btn-label", "fill-a"] {
        assert!(
            !xml_d1.contains(forbidden),
            "depth 1 must omit grandchild `{forbidden}`:\n{xml_d1}"
        );
    }
}
