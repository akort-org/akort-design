use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, InstanceOverride, NodeId, NodeKind, OccurrenceId, OverrideValue,
    PageMeta, Paint, PaintKind, PropertyValue, SourceId, TextData,
};
use akort_design::limits::{MAX_EXPANDED_INSTANCES, MAX_INSTANCE_DEPTH};
use akort_design::scene::{expand_scene, expand_subtree};

use crate::common::make_node;

#[test]
fn recursive_instance_variant_override_expansion_and_guards() {
    let mut doc = AkDesignDocument {
        name: "Components".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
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
            value: OverrideValue::Property(PropertyValue::from("Large")),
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
            background_token: None,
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
            value: OverrideValue::Property(PropertyValue::from("Large")),
        },
        InstanceOverride {
            target_path: "__akort_empty_slot__:body".to_owned(),
            value: OverrideValue::Property(PropertyValue::Array(Vec::new())),
        },
    ];

    let mut doc = AkDesignDocument {
        name: "EmptySlot".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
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
        value: OverrideValue::Property(PropertyValue::Array(Vec::new())),
    }];

    let mut doc = AkDesignDocument {
        name: "SlotAnchor".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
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
            background_token: None,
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
            background_token: None,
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
