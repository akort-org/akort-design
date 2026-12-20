use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, InstanceOverride, LayoutBox, NodeId, NodeKind, NodeRecord,
    OccurrenceId, OverrideValue, PageMeta, Paint, PaintKind, SourceId, TextData, Transform2D,
    WireGuid,
};
use akort_design::limits::{MAX_EXPANDED_INSTANCES, MAX_INSTANCE_DEPTH};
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
    let label_occ = OccurrenceId::new("screen/hero-card/cta/label");
    let icon_occ = OccurrenceId::new("screen/hero-card/cta/icon");
    let cta_occ = OccurrenceId::new("screen/hero-card/cta");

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
