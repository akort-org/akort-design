use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    DocumentColorProfile, InstanceOverride, NodeId, NodeKind, OverrideValue, PluginDataRecord,
    PreservedFigData, PropertyValue, WireGuid,
};
use akort_design::vcs::{merge_scenes, validate_document_invariants};

use crate::common::{make_node, sample_base_document};

#[test]
fn validate_and_merge_reconcile_sibling_order_keys() {
    // 1. Duplicate sibling order_keys fail validation.
    let mut dup_order = sample_base_document();
    dup_order
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .order_key = "a0".to_owned();
    assert!(matches!(
        validate_document_invariants(&dup_order),
        Err(DesignError::Validation(_))
    ));

    // 2. Out-of-order sibling order_keys fail validation.
    let mut out_of_order = sample_base_document();
    out_of_order
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .order_key = "a5".to_owned();
    out_of_order
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .order_key = "a1".to_owned();
    assert!(matches!(
        validate_document_invariants(&out_of_order),
        Err(DesignError::Validation(_))
    ));

    // 3. Duplicate root_children order_keys fail validation.
    let mut dup_roots = sample_base_document();
    let mut second_ab = make_node(
        "settings",
        Some("settings"),
        NodeKind::Frame,
        "Settings",
        None,
        1440.0,
        900.0,
    );
    second_ab.is_artboard = true;
    second_ab.order_key = "a0".to_owned();
    dup_roots.pages[0].root_children.push(second_ab.id.clone());
    dup_roots.nodes.insert(second_ab.id.clone(), second_ab);
    assert!(matches!(
        validate_document_invariants(&dup_roots),
        Err(DesignError::Validation(_))
    ));

    // 3b. Non-empty sibling order_key with invalid ASCII space fails validation.
    let mut bad_chars = sample_base_document();
    bad_chars
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .order_key = "bad key".to_owned();
    assert!(matches!(
        validate_document_invariants(&bad_chars),
        Err(DesignError::Validation(_))
    ));

    // 4. Concurrent insertions with identical order_key="a2" must reconcile deterministically into strictly increasing keys.
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    let mut footer_a = make_node(
        "footer-a",
        Some("dashboard.footer-a"),
        NodeKind::Frame,
        "Footer A",
        Some("dashboard"),
        1440.0,
        40.0,
    );
    footer_a.order_key = "a2".to_owned();
    ours.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .push(footer_a.id.clone());
    ours.nodes.insert(footer_a.id.clone(), footer_a);

    let mut footer_b = make_node(
        "footer-b",
        Some("dashboard.footer-b"),
        NodeKind::Frame,
        "Footer B",
        Some("dashboard"),
        1440.0,
        40.0,
    );
    footer_b.order_key = "a2".to_owned();
    theirs
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .push(footer_b.id.clone());
    theirs.nodes.insert(footer_b.id.clone(), footer_b);

    let forward = merge_scenes(&base, &ours, &theirs).expect("forward merge must reconcile keys");
    let reversed = merge_scenes(&base, &theirs, &ours).expect("reversed merge must reconcile keys");
    assert!(forward.conflicts.is_empty());
    assert!(reversed.conflicts.is_empty());
    validate_document_invariants(&forward.document).expect("forward merged doc valid");
    validate_document_invariants(&reversed.document).expect("reversed merged doc valid");

    let children = &forward
        .document
        .nodes
        .get(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children;
    assert_eq!(children.len(), 4);
    let keys_forward: Vec<&str> = children
        .iter()
        .map(|id| forward.document.nodes[id].order_key.as_str())
        .collect();
    let keys_reversed: Vec<&str> = reversed
        .document
        .nodes
        .get(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .iter()
        .map(|id| reversed.document.nodes[id].order_key.as_str())
        .collect();
    assert!(keys_forward.iter().all(|k| !k.is_empty()));
    assert!(keys_forward.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(keys_forward, keys_reversed);
}

#[test]
fn validate_invariants_scopes_nested_overrides_across_intermediate_frames() {
    let mut doc = sample_base_document();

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
    btn_set.children = vec![NodeId::new("btn-sm"), NodeId::new("btn-lg")];

    let mut btn_sm = make_node(
        "btn-sm",
        Some("components.btn-set.sm"),
        NodeKind::Component,
        "Size=Small",
        Some("btn-set"),
        80.0,
        32.0,
    );
    btn_sm.order_key = "a0".to_owned();

    let mut btn_lg = make_node(
        "btn-lg",
        Some("components.btn-set.lg"),
        NodeKind::Component,
        "Size=Large",
        Some("btn-set"),
        140.0,
        48.0,
    );
    btn_lg.order_key = "a1".to_owned();
    btn_lg.children = vec![NodeId::new("btn-lg-glyph")];

    let mut btn_lg_glyph = make_node(
        "btn-lg-glyph",
        Some("glyph"),
        NodeKind::Icon,
        "Glyph",
        Some("btn-lg"),
        16.0,
        16.0,
    );
    btn_lg_glyph.order_key = "a0".to_owned();

    // Card component contains an ordinary intermediate Frame `card-header` (`source_id: "header"`) wrapping `cta`.
    let mut card = make_node(
        "card-comp",
        Some("components.card"),
        NodeKind::Component,
        "Card",
        None,
        320.0,
        160.0,
    );
    card.order_key = "b1".to_owned();
    card.children = vec![NodeId::new("card-header")];

    let mut card_header = make_node(
        "card-header",
        Some("header"),
        NodeKind::Frame,
        "Header Wrap",
        Some("card-comp"),
        320.0,
        48.0,
    );
    card_header.order_key = "a0".to_owned();
    card_header.children = vec![NodeId::new("card-cta")];

    let mut card_cta = make_node(
        "card-cta",
        Some("cta"),
        NodeKind::Instance,
        "CTA",
        Some("card-header"),
        80.0,
        32.0,
    );
    card_cta.order_key = "a0".to_owned();
    card_cta.component_id = Some(NodeId::new("btn-set"));

    let mut hero_card = make_node(
        "hero-card",
        Some("dashboard.hero-card"),
        NodeKind::Instance,
        "Hero Card",
        Some("body"),
        320.0,
        160.0,
    );
    hero_card.order_key = "a0".to_owned();
    hero_card.component_id = Some(NodeId::new("card-comp"));
    hero_card.instance_overrides = vec![
        InstanceOverride {
            target_path: "header/cta/Size".to_owned(),
            value: OverrideValue::Property(PropertyValue::from("Large")),
        },
        InstanceOverride {
            target_path: "header/cta/glyph".to_owned(),
            value: OverrideValue::Icon("star".to_owned()),
        },
    ];

    doc.pages[0].root_children.push(btn_set.id.clone());
    doc.pages[0].root_children.push(card.id.clone());
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(hero_card.id.clone());
    for node in [
        btn_set,
        btn_sm,
        btn_lg,
        btn_lg_glyph,
        card,
        card_header,
        card_cta,
        hero_card,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants(&doc)
        .expect("nested override scoped through intermediate Frame must select Large variant");

    // Without `header/cta/Size = "Large"`, `cta` defaults to Small which has no `glyph` child.
    let mut missing_size_override = doc.clone();
    missing_size_override
        .nodes
        .get_mut(&NodeId::new("hero-card"))
        .expect("hero-card")
        .instance_overrides = vec![InstanceOverride {
        target_path: "header/cta/glyph".to_owned(),
        value: OverrideValue::Icon("star".to_owned()),
    }];
    assert!(matches!(
        validate_document_invariants(&missing_size_override),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn merge_plugin_data_repeated_records_preserves_deletion() {
    let mut base = sample_base_document();
    base.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(WireGuid::new(1, 2));
    let rec_a = PluginDataRecord {
        plugin_id: "p".to_owned(),
        key: "k".to_owned(),
        value: "a".to_owned(),
    };
    let rec_b = PluginDataRecord {
        plugin_id: "p".to_owned(),
        key: "k".to_owned(),
        value: "b".to_owned(),
    };
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            plugin_data: BTreeMap::from([(
                WireGuid::new(1, 2),
                vec![rec_a.clone(), rec_a.clone()],
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    ours.preserved
        .as_mut()
        .expect("ours preserved")
        .plugin_data
        .insert(
            WireGuid::new(1, 2),
            vec![rec_a.clone(), rec_a.clone(), rec_b.clone()],
        );

    let mut theirs = base.clone();
    theirs
        .preserved
        .as_mut()
        .expect("theirs preserved")
        .plugin_data
        .insert(WireGuid::new(1, 2), vec![rec_a.clone()]);

    let merged =
        merge_scenes(&base, &ours, &theirs).expect("repeated plugin record merge must succeed");
    assert!(merged.conflicts.is_empty());
    let merged_recs = merged
        .document
        .preserved
        .as_ref()
        .and_then(|p| p.plugin_data.get(&WireGuid::new(1, 2)))
        .expect("merged plugin_data present");
    assert_eq!(merged_recs, &vec![rec_a, rec_b]);
}

#[test]
fn merge_independent_sibling_reorders_cleanly_and_conflicts_on_overlapping_reorders() {
    let mut base = sample_base_document();
    for (id, sid, key) in [
        ("item-a", "dashboard.body.item-a", "a0"),
        ("item-b", "dashboard.body.item-b", "a1"),
        ("item-c", "dashboard.body.item-c", "a2"),
        ("item-d", "dashboard.body.item-d", "a3"),
    ] {
        let mut item = make_node(
            id,
            Some(sid),
            NodeKind::Frame,
            id,
            Some("body"),
            100.0,
            40.0,
        );
        item.order_key = key.to_owned();
        base.nodes
            .get_mut(&NodeId::new("body"))
            .expect("body")
            .children
            .push(item.id.clone());
        base.nodes.insert(item.id.clone(), item);
    }
    validate_document_invariants(&base).expect("base with 4 siblings must be valid");

    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-b"),
        NodeId::new("item-a"),
        NodeId::new("item-c"),
        NodeId::new("item-d"),
    ];
    ours.nodes
        .get_mut(&NodeId::new("item-b"))
        .expect("item-b")
        .order_key = "a0".to_owned();
    ours.nodes
        .get_mut(&NodeId::new("item-a"))
        .expect("item-a")
        .order_key = "a1".to_owned();
    validate_document_invariants(&ours).expect("ours swap valid");

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-a"),
        NodeId::new("item-b"),
        NodeId::new("item-d"),
        NodeId::new("item-c"),
    ];
    theirs
        .nodes
        .get_mut(&NodeId::new("item-d"))
        .expect("item-d")
        .order_key = "a2".to_owned();
    theirs
        .nodes
        .get_mut(&NodeId::new("item-c"))
        .expect("item-c")
        .order_key = "a3".to_owned();
    validate_document_invariants(&theirs).expect("theirs swap valid");

    let forward = merge_scenes(&base, &ours, &theirs)
        .expect("independent sibling reorders must merge cleanly");
    let reverse = merge_scenes(&base, &theirs, &ours)
        .expect("symmetric independent sibling reorders must merge cleanly");
    assert!(forward.conflicts.is_empty());
    assert!(reverse.conflicts.is_empty());
    validate_document_invariants(&forward.document).expect("forward merged doc valid");
    validate_document_invariants(&reverse.document).expect("reverse merged doc valid");

    let expected_order = vec![
        NodeId::new("item-b"),
        NodeId::new("item-a"),
        NodeId::new("item-d"),
        NodeId::new("item-c"),
    ];
    let forward_children = &forward.document.nodes[&NodeId::new("body")].children;
    let reverse_children = &reverse.document.nodes[&NodeId::new("body")].children;
    assert_eq!(forward_children, &expected_order);
    assert_eq!(reverse_children, &expected_order);
    let forward_keys: Vec<&str> = forward_children
        .iter()
        .map(|id| forward.document.nodes[id].order_key.as_str())
        .collect();
    assert!(forward_keys.iter().all(|k| !k.is_empty()));
    assert!(forward_keys.windows(2).all(|w| w[0] < w[1]));

    // Independent reorders combined with disjoint sibling insertions also merge cleanly.
    let mut ours_ins = ours.clone();
    let mut new_x = make_node(
        "new-x",
        Some("dashboard.body.new-x"),
        NodeKind::Frame,
        "new-x",
        Some("body"),
        100.0,
        40.0,
    );
    new_x.order_key = "a0P".to_owned();
    ours_ins
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .insert(1, new_x.id.clone());
    ours_ins.nodes.insert(new_x.id.clone(), new_x);

    let mut theirs_ins = theirs.clone();
    let mut new_y = make_node(
        "new-y",
        Some("dashboard.body.new-y"),
        NodeKind::Frame,
        "new-y",
        Some("body"),
        100.0,
        40.0,
    );
    new_y.order_key = "a2P".to_owned();
    theirs_ins
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .insert(3, new_y.id.clone());
    theirs_ins.nodes.insert(new_y.id.clone(), new_y);

    let merged_ins = merge_scenes(&base, &ours_ins, &theirs_ins)
        .expect("independent reorders plus insertions must merge cleanly");
    assert!(merged_ins.conflicts.is_empty());
    validate_document_invariants(&merged_ins.document).expect("merged_ins valid");
    assert_eq!(
        merged_ins.document.nodes[&NodeId::new("body")].children,
        vec![
            NodeId::new("item-b"),
            NodeId::new("new-x"),
            NodeId::new("item-a"),
            NodeId::new("item-d"),
            NodeId::new("new-y"),
            NodeId::new("item-c"),
        ]
    );

    // Overlapping cyclic reorders ([A,B,C] -> [B,A,C] vs [A,C,B]) must still emit a conflict.
    let mut base3 = sample_base_document();
    for (id, sid, key) in [
        ("item-a", "dashboard.body.item-a", "a0"),
        ("item-b", "dashboard.body.item-b", "a1"),
        ("item-c", "dashboard.body.item-c", "a2"),
    ] {
        let mut item = make_node(
            id,
            Some(sid),
            NodeKind::Frame,
            id,
            Some("body"),
            100.0,
            40.0,
        );
        item.order_key = key.to_owned();
        base3
            .nodes
            .get_mut(&NodeId::new("body"))
            .expect("body")
            .children
            .push(item.id.clone());
        base3.nodes.insert(item.id.clone(), item);
    }

    let mut ours3 = base3.clone();
    ours3
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-b"),
        NodeId::new("item-a"),
        NodeId::new("item-c"),
    ];
    ours3
        .nodes
        .get_mut(&NodeId::new("item-b"))
        .expect("item-b")
        .order_key = "a0".to_owned();
    ours3
        .nodes
        .get_mut(&NodeId::new("item-a"))
        .expect("item-a")
        .order_key = "a1".to_owned();

    let mut theirs3 = base3.clone();
    theirs3
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-a"),
        NodeId::new("item-c"),
        NodeId::new("item-b"),
    ];
    theirs3
        .nodes
        .get_mut(&NodeId::new("item-c"))
        .expect("item-c")
        .order_key = "a1".to_owned();
    theirs3
        .nodes
        .get_mut(&NodeId::new("item-b"))
        .expect("item-b")
        .order_key = "a2".to_owned();

    let conflict_res = merge_scenes(&base3, &ours3, &theirs3)
        .expect("overlapping sibling reorder conflict must still return valid IR");
    assert!(
        conflict_res
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:dashboard.body" && c.property == "children"),
        "overlapping cyclic sibling reorders must report a children conflict"
    );
    validate_document_invariants(&conflict_res.document)
        .expect("conflicting reorder candidate IR must remain valid");
}
