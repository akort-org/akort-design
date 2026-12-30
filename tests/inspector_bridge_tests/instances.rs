use std::collections::BTreeMap;

use akort_design::inspector_bridge::{
    ProjectionOptions, project_to_inspector_v1, validate_inspector_v1_json,
};
use akort_design::ir::{
    AutoLayout, CornerRadii, InstanceOverride, LayoutMode, NodeId, NodeKind, NodeRecord,
    OccurrenceId, OverrideValue, Padding, PropertyValue, SourceId, TextData, TextStyle,
};
use serde_json::Value;

use crate::common::{layout_box, make_artboard, make_doc_with_page, solid_paint};

#[test]
fn projects_direct_component_instances_with_overrides_variants_and_cycle_guard() {
    let btn_set = NodeRecord {
        id: NodeId::new("btn-set"),
        kind: NodeKind::ComponentSet,
        name: "ButtonSet".to_owned(),
        children: vec![NodeId::new("btn-sm"), NodeId::new("btn-lg")],
        ..NodeRecord::default()
    };
    let btn_sm = NodeRecord {
        id: NodeId::new("btn-sm"),
        parent: Some(btn_set.id.clone()),
        kind: NodeKind::Component,
        name: "Size=Small".to_owned(),
        children: vec![NodeId::new("lbl-sm")],
        ..NodeRecord::default()
    };
    let lbl_sm = NodeRecord {
        id: NodeId::new("lbl-sm"),
        source_id: Some(SourceId::new_unchecked("label")),
        parent: Some(btn_sm.id.clone()),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Small".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let btn_lg = NodeRecord {
        id: NodeId::new("btn-lg"),
        parent: Some(btn_set.id.clone()),
        kind: NodeKind::Component,
        name: "Size=Large".to_owned(),
        children: vec![
            NodeId::new("lbl-lg"),
            NodeId::new("img-lg"),
            NodeId::new("ico-lg"),
            NodeId::new("bg-lg"),
        ],
        ..NodeRecord::default()
    };
    let lbl_lg = NodeRecord {
        id: NodeId::new("lbl-lg"),
        source_id: Some(SourceId::new_unchecked("label")),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Text,
        name: "Label".to_owned(),
        text: Some(TextData {
            content: "Large".to_owned(),
            default_style: TextStyle {
                font_size: 16.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let img_lg = NodeRecord {
        id: NodeId::new("img-lg"),
        source_id: Some(SourceId::new_unchecked("photo")),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Image,
        name: "Photo".to_owned(),
        width: 24.0,
        height: 24.0,
        image_asset: Some("assets/default.png".to_owned()),
        ..NodeRecord::default()
    };
    let ico_lg = NodeRecord {
        id: NodeId::new("ico-lg"),
        source_id: Some(SourceId::new_unchecked("icon")),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Icon,
        name: "Glyph".to_owned(),
        width: 16.0,
        height: 16.0,
        icon_name: Some("star".to_owned()),
        ..NodeRecord::default()
    };
    let bg_lg = NodeRecord {
        id: NodeId::new("bg-lg"),
        parent: Some(btn_lg.id.clone()),
        kind: NodeKind::Rectangle,
        name: "Surface".to_owned(),
        width: 120.0,
        height: 40.0,
        fills: vec![solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };

    let card = NodeRecord {
        id: NodeId::new("card"),
        kind: NodeKind::Component,
        name: "Card".to_owned(),
        width: 300.0,
        height: 120.0,
        children: vec![NodeId::new("hdr"), NodeId::new("card-cta")],
        ..NodeRecord::default()
    };
    let hdr = NodeRecord {
        id: NodeId::new("hdr"),
        source_id: Some(SourceId::new_unchecked("header")),
        parent: Some(card.id.clone()),
        kind: NodeKind::Frame,
        name: "Header".to_owned(),
        width: 280.0,
        height: 40.0,
        children: vec![NodeId::new("hdr-title")],
        ..NodeRecord::default()
    };
    let hdr_title = NodeRecord {
        id: NodeId::new("hdr-title"),
        source_id: Some(SourceId::new_unchecked("title")),
        parent: Some(hdr.id.clone()),
        kind: NodeKind::Text,
        name: "Title".to_owned(),
        text: Some(TextData {
            content: "Card".to_owned(),
            default_style: TextStyle {
                font_size: 18.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let card_cta = NodeRecord {
        id: NodeId::new("card-cta"),
        source_id: Some(SourceId::new_unchecked("cta")),
        parent: Some(card.id.clone()),
        kind: NodeKind::Instance,
        name: "CTA".to_owned(),
        width: 140.0,
        height: 44.0,
        component_id: Some(btn_set.id.clone()),
        instance_overrides: vec![InstanceOverride {
            target_path: "Size".to_owned(),
            value: OverrideValue::Property(PropertyValue::from("Large")),
        }],
        ..NodeRecord::default()
    };

    let mut board = make_artboard("screen", "Direct Instances", 400.0, 400.0);
    board.children = vec![NodeId::new("card-1"), NodeId::new("card-2")];

    let card_1 = NodeRecord {
        id: NodeId::new("card-1"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        width: 300.0,
        height: 120.0,
        component_id: Some(card.id.clone()),
        instance_overrides: vec![
            InstanceOverride {
                target_path: "header/title".to_owned(),
                value: OverrideValue::Text("Pro Plan".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/label".to_owned(),
                value: OverrideValue::Text("Upgrade".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/photo".to_owned(),
                value: OverrideValue::ImageAsset("assets/pro.png".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/Glyph".to_owned(),
                value: OverrideValue::Visible(false),
            },
            InstanceOverride {
                target_path: "cta/bg-lg".to_owned(),
                value: OverrideValue::Fills(vec![solid_paint(0.0, 1.0, 0.0, 1.0, 1.0, None)]),
            },
        ],
        ..NodeRecord::default()
    };
    let card_2 = NodeRecord {
        id: NodeId::new("card-2"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        width: 300.0,
        height: 120.0,
        component_id: Some(card.id.clone()),
        instance_overrides: vec![
            InstanceOverride {
                target_path: "Title".to_owned(),
                value: OverrideValue::Text("Free Plan".to_owned()),
            },
            InstanceOverride {
                target_path: "cta/icon".to_owned(),
                value: OverrideValue::Icon("check".to_owned()),
            },
        ],
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Direct Instances",
        vec![board.id.clone()],
        vec![
            board, btn_set, btn_sm, lbl_sm, btn_lg, lbl_lg, img_lg, ico_lg, bg_lg, card, hdr,
            hdr_title, card_cta, card_1, card_2,
        ],
    );

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("screen"),
        layout_box(0.0, 0.0, 400.0, 400.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-1"),
        layout_box(10.0, 20.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-1/header"),
        layout_box(20.0, 30.0, 280.0, 40.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-1/header/title"),
        layout_box(28.0, 36.0, 120.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-2"),
        layout_box(10.0, 160.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-2/header"),
        layout_box(25.0, 175.0, 280.0, 40.0),
    );
    layout.insert(
        OccurrenceId::new("screen/card-2/header/title"),
        layout_box(37.0, 185.0, 120.0, 20.0),
    );

    let result = project_to_inspector_v1(&doc, &layout, &ProjectionOptions::default())
        .expect("direct instance projection succeeds");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let cards = parsed["artboards"][0]["children"]
        .as_array()
        .expect("cards");
    assert_eq!(cards.len(), 2);

    let c1_hdr = &cards[0]["children"][0];
    assert_eq!(c1_hdr["x"], 10.0);
    assert_eq!(c1_hdr["y"], 10.0);
    assert_eq!(c1_hdr["children"][0]["text"], "Pro Plan");
    assert_eq!(c1_hdr["children"][0]["x"], 8.0);
    assert_eq!(c1_hdr["children"][0]["y"], 6.0);

    let c1_cta_children = cards[0]["children"][1]["children"]
        .as_array()
        .expect("cta1");
    assert_eq!(c1_cta_children.len(), 3);
    assert_eq!(c1_cta_children[0]["text"], "Upgrade");
    assert_eq!(c1_cta_children[1]["type"], "image");
    assert_eq!(c1_cta_children[1]["asset"], "assets/pro.png");
    assert_eq!(c1_cta_children[2]["fill"], "#00ff00");

    let c2_hdr = &cards[1]["children"][0];
    assert_eq!(c2_hdr["x"], 15.0);
    assert_eq!(c2_hdr["y"], 15.0);
    assert_eq!(c2_hdr["children"][0]["text"], "Free Plan");
    assert_eq!(c2_hdr["children"][0]["x"], 12.0);
    assert_eq!(c2_hdr["children"][0]["y"], 10.0);
    assert_ne!(c1_hdr["children"][0]["id"], c2_hdr["children"][0]["id"]);

    let c2_cta_children = cards[1]["children"][1]["children"]
        .as_array()
        .expect("cta2");
    assert_eq!(c2_cta_children.len(), 4);
    assert_eq!(c2_cta_children[0]["text"], "Large");
    assert_eq!(c2_cta_children[1]["asset"], "assets/default.png");
    assert_eq!(c2_cta_children[3]["fill"], "#ff0000");

    let mut cyc_board = make_artboard("cyc-board", "Cyclic", 200.0, 200.0);
    cyc_board.children = vec![NodeId::new("top-inst")];
    let top_inst = NodeRecord {
        id: NodeId::new("top-inst"),
        parent: Some(cyc_board.id.clone()),
        kind: NodeKind::Instance,
        width: 100.0,
        height: 100.0,
        component_id: Some(NodeId::new("comp-a")),
        ..NodeRecord::default()
    };
    let comp_a = NodeRecord {
        id: NodeId::new("comp-a"),
        kind: NodeKind::Component,
        children: vec![NodeId::new("inst-b")],
        ..NodeRecord::default()
    };
    let inst_b = NodeRecord {
        id: NodeId::new("inst-b"),
        parent: Some(comp_a.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(NodeId::new("comp-b")),
        ..NodeRecord::default()
    };
    let comp_b = NodeRecord {
        id: NodeId::new("comp-b"),
        kind: NodeKind::Component,
        children: vec![NodeId::new("inst-a")],
        ..NodeRecord::default()
    };
    let inst_a = NodeRecord {
        id: NodeId::new("inst-a"),
        parent: Some(comp_b.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(NodeId::new("comp-a")),
        ..NodeRecord::default()
    };
    let cyc_doc = make_doc_with_page(
        "Cyclic Components",
        vec![cyc_board.id.clone()],
        vec![cyc_board, top_inst, comp_a, inst_b, comp_b, inst_a],
    );
    let cyc_res =
        project_to_inspector_v1(&cyc_doc, &BTreeMap::new(), &ProjectionOptions::default())
            .expect("cyclic component graph terminates cleanly");
    assert!(cyc_res.warnings.iter().any(|w| w.contains("cyclic")));
    validate_inspector_v1_json(cyc_res.json.as_bytes()).expect("valid");
}
#[test]
fn direct_instance_inherits_component_properties_and_substitutes_slots() {
    let comp_card = NodeRecord {
        id: NodeId::new("comp-card"),
        kind: NodeKind::Component,
        name: "Card".to_owned(),
        width: 240.0,
        height: 120.0,
        fills: vec![solid_paint(0.2, 0.4, 0.8, 1.0, 1.0, None)],
        corner_radii: CornerRadii::uniform(12.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 8.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        }),
        children: vec![NodeId::new("slot-header"), NodeId::new("body-wrap")],
        ..NodeRecord::default()
    };
    let slot_header = NodeRecord {
        id: NodeId::new("slot-header"),
        parent: Some(comp_card.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("header".to_owned()),
        text: Some(TextData {
            content: "Default Header".to_owned(),
            default_style: TextStyle {
                font_size: 16.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let body_wrap = NodeRecord {
        id: NodeId::new("body-wrap"),
        parent: Some(comp_card.id.clone()),
        kind: NodeKind::Frame,
        width: 208.0,
        height: 40.0,
        children: vec![NodeId::new("slot-body")],
        ..NodeRecord::default()
    };
    let slot_body = NodeRecord {
        id: NodeId::new("slot-body"),
        parent: Some(body_wrap.id.clone()),
        kind: NodeKind::Rectangle,
        slot_name: Some("body".to_owned()),
        width: 40.0,
        height: 20.0,
        fills: vec![solid_paint(1.0, 0.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };

    let mut board = make_artboard("screen", "Slots", 400.0, 300.0);
    board.children = vec![NodeId::new("my-card")];

    let my_card = NodeRecord {
        id: NodeId::new("my-card"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(comp_card.id.clone()),
        children: vec![
            NodeId::new("custom-header"),
            NodeId::new("custom-body"),
            NodeId::new("extra-footer"),
        ],
        ..NodeRecord::default()
    };
    let custom_header = NodeRecord {
        id: NodeId::new("custom-header"),
        parent: Some(my_card.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("header".to_owned()),
        text: Some(TextData {
            content: "Custom Title".to_owned(),
            default_style: TextStyle {
                font_size: 18.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let custom_body = NodeRecord {
        id: NodeId::new("custom-body"),
        parent: Some(my_card.id.clone()),
        kind: NodeKind::Rectangle,
        slot_name: Some("body".to_owned()),
        width: 60.0,
        height: 24.0,
        fills: vec![solid_paint(0.0, 1.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };
    let extra_footer = NodeRecord {
        id: NodeId::new("extra-footer"),
        parent: Some(my_card.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("footer".to_owned()),
        text: Some(TextData {
            content: "Trailing Slot".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Direct Inheritance and Slots",
        vec![board.id.clone()],
        vec![
            board,
            comp_card,
            slot_header,
            body_wrap,
            slot_body,
            my_card,
            custom_header,
            custom_body,
            extra_footer,
        ],
    );

    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("direct instance inherits properties and substitutes slots");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let card_json = &parsed["artboards"][0]["children"][0];

    assert_eq!(card_json["width"], 240.0);
    assert_eq!(card_json["height"], 120.0);
    assert_eq!(card_json["fill"], "#3366cc");
    assert_eq!(card_json["radius"], 12.0);
    assert_eq!(card_json["layout"], "column");
    assert_eq!(card_json["gap"], 8.0);
    assert_eq!(card_json["padding"], 16.0);

    let card_children = card_json["children"].as_array().expect("card children");
    assert_eq!(card_children.len(), 3);
    assert_eq!(card_children[0]["text"], "Custom Title");
    assert_eq!(card_children[1]["children"][0]["fill"], "#00ff00");
    assert_eq!(card_children[2]["text"], "Trailing Slot");
}

#[test]
fn a_stated_radius_of_zero_beats_the_component() {
    let mut board = make_artboard("screen", "Corners", 400.0, 300.0);
    board.children = vec![NodeId::new("round"), NodeId::new("sharp")];
    let component = NodeRecord {
        id: NodeId::new("c"),
        kind: NodeKind::Component,
        name: "C".to_owned(),
        width: 40.0,
        height: 40.0,
        corner_radii: CornerRadii::uniform(12.0),
        fills: vec![solid_paint(0.0, 0.0, 0.0, 1.0, 1.0, None)],
        ..NodeRecord::default()
    };
    let instance = |id: &str| NodeRecord {
        id: NodeId::new(id),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(component.id.clone()),
        ..NodeRecord::default()
    };
    let (round, mut sharp) = (instance("round"), instance("sharp"));
    sharp.state_corner_radii(CornerRadii::default());
    let roots = vec![board.id.clone()];
    let doc = make_doc_with_page("Corners", roots, vec![board, component, round, sharp]);
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("projection");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let children = &parsed["artboards"][0]["children"];
    assert_eq!(children[0]["radius"], 12.0);
    assert!(
        children[1]["radius"]
            .as_f64()
            .is_none_or(|radius| radius == 0.0)
    );
}

#[test]
fn wide_hidden_component_instances_bounded_by_traversal_work_budget() {
    let hidden_count = 200usize;
    let instance_count = 200usize;
    let mut comp = NodeRecord {
        id: NodeId::new("hidden-heavy"),
        kind: NodeKind::Component,
        width: 50.0,
        height: 50.0,
        ..NodeRecord::default()
    };
    let mut nodes = Vec::with_capacity(hidden_count + instance_count + 2);
    for h in 0..hidden_count {
        let hid = NodeId::new(format!("h-{h}"));
        comp.children.push(hid.clone());
        nodes.push(NodeRecord {
            id: hid,
            parent: Some(comp.id.clone()),
            kind: NodeKind::Rectangle,
            visible: false,
            width: 4.0,
            height: 4.0,
            ..NodeRecord::default()
        });
    }
    let comp_id = comp.id.clone();
    nodes.push(comp);

    let mut board = make_artboard("board", "Wide Hidden", 400.0, 400.0);
    for i in 0..instance_count {
        let iid = NodeId::new(format!("inst-{i}"));
        board.children.push(iid.clone());
        nodes.push(NodeRecord {
            id: iid,
            parent: Some(board.id.clone()),
            kind: NodeKind::Instance,
            width: 50.0,
            height: 50.0,
            component_id: Some(comp_id.clone()),
            ..NodeRecord::default()
        });
    }
    let board_id = board.id.clone();
    nodes.push(board);

    let doc = make_doc_with_page("Wide Hidden", vec![board_id], nodes);
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("bounded work budget succeeds cleanly");
    assert_eq!(result.artboard_count, 1);
    assert!(result.layer_count < instance_count);
    assert!(result.warnings.iter().any(|w| w.contains("work budget")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}
#[test]
fn direct_slot_hidden_wrapper_no_leak_and_empty_array_override_clears_slot() {
    let comp = NodeRecord {
        id: NodeId::new("comp-slot-edge"),
        kind: NodeKind::Component,
        name: "SlotEdge".to_owned(),
        width: 200.0,
        height: 100.0,
        children: vec![
            NodeId::new("hidden-wrap"),
            NodeId::new("clearable-slot"),
            NodeId::new("outer-slot"),
            NodeId::new("kept-label"),
        ],
        ..NodeRecord::default()
    };
    let outer_slot = NodeRecord {
        id: NodeId::new("outer-slot"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Frame,
        slot_name: Some("outer".to_owned()),
        width: 100.0,
        height: 40.0,
        children: vec![NodeId::new("nested-inner-slot")],
        ..NodeRecord::default()
    };
    let nested_inner_slot = NodeRecord {
        id: NodeId::new("nested-inner-slot"),
        parent: Some(outer_slot.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("inner".to_owned()),
        text: Some(TextData {
            content: "Default Inner".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let hidden_wrap = NodeRecord {
        id: NodeId::new("hidden-wrap"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Frame,
        visible: false,
        width: 100.0,
        height: 40.0,
        children: vec![NodeId::new("hidden-slot")],
        ..NodeRecord::default()
    };
    let hidden_slot = NodeRecord {
        id: NodeId::new("hidden-slot"),
        parent: Some(hidden_wrap.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("secret".to_owned()),
        text: Some(TextData {
            content: "Hidden Default".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let clearable_slot = NodeRecord {
        id: NodeId::new("clearable-slot"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("badge".to_owned()),
        text: Some(TextData {
            content: "Default Badge".to_owned(),
            default_style: TextStyle {
                font_size: 12.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let kept_label = NodeRecord {
        id: NodeId::new("kept-label"),
        parent: Some(comp.id.clone()),
        kind: NodeKind::Text,
        text: Some(TextData {
            content: "Always Visible".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let mut board = make_artboard("screen", "Slot Edge", 300.0, 200.0);
    board.children = vec![NodeId::new("inst-slot-edge")];
    let inst = NodeRecord {
        id: NodeId::new("inst-slot-edge"),
        parent: Some(board.id.clone()),
        kind: NodeKind::Instance,
        component_id: Some(comp.id.clone()),
        children: vec![NodeId::new("secret-fill"), NodeId::new("inner-fill")],
        instance_overrides: vec![
            InstanceOverride {
                target_path: "slot:badge".to_owned(),
                value: OverrideValue::Property(PropertyValue::Array(Vec::new())),
            },
            InstanceOverride {
                target_path: "slot:outer".to_owned(),
                value: OverrideValue::Property(PropertyValue::Array(Vec::new())),
            },
        ],
        ..NodeRecord::default()
    };
    let secret_fill = NodeRecord {
        id: NodeId::new("secret-fill"),
        parent: Some(inst.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("secret".to_owned()),
        text: Some(TextData {
            content: "Leaked Secret".to_owned(),
            default_style: TextStyle {
                font_size: 14.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let inner_fill = NodeRecord {
        id: NodeId::new("inner-fill"),
        parent: Some(inst.id.clone()),
        kind: NodeKind::Text,
        slot_name: Some("inner".to_owned()),
        text: Some(TextData {
            content: "Retained Inner Fill".to_owned(),
            default_style: TextStyle {
                font_size: 13.0,
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let doc = make_doc_with_page(
        "Slot Edge",
        vec![board.id.clone()],
        vec![
            board,
            comp,
            hidden_wrap,
            hidden_slot,
            clearable_slot,
            outer_slot,
            nested_inner_slot,
            kept_label,
            inst,
            secret_fill,
            inner_fill,
        ],
    );

    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("slot edge cases project cleanly");
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
    let parsed: Value = serde_json::from_str(&result.json).expect("json");
    let inst_children = parsed["artboards"][0]["children"][0]["children"]
        .as_array()
        .expect("inst children");
    assert_eq!(inst_children.len(), 2);
    assert_eq!(inst_children[0]["text"], "Always Visible");
    assert_eq!(inst_children[1]["text"], "Retained Inner Fill");
}
#[test]
fn wide_component_set_variant_scan_bounded_by_work_budget() {
    let variant_count = 200usize;
    let instance_count = 200usize;
    let mut set_node = NodeRecord {
        id: NodeId::new("huge-set"),
        kind: NodeKind::ComponentSet,
        name: "HugeSet".to_owned(),
        ..NodeRecord::default()
    };
    let mut nodes = Vec::with_capacity(variant_count + instance_count + 2);
    for v in 0..variant_count {
        let vid = NodeId::new(format!("var-{v}"));
        set_node.children.push(vid.clone());
        nodes.push(NodeRecord {
            id: vid,
            parent: Some(set_node.id.clone()),
            kind: NodeKind::Component,
            name: format!("Size=V{v}"),
            width: 40.0,
            height: 20.0,
            ..NodeRecord::default()
        });
    }
    let set_id = set_node.id.clone();
    nodes.push(set_node);

    let mut board = make_artboard("board", "Wide Variants", 400.0, 400.0);
    for i in 0..instance_count {
        let iid = NodeId::new(format!("inst-v-{i}"));
        board.children.push(iid.clone());
        nodes.push(NodeRecord {
            id: iid,
            parent: Some(board.id.clone()),
            kind: NodeKind::Instance,
            component_id: Some(set_id.clone()),
            instance_overrides: vec![InstanceOverride {
                target_path: "Size".to_owned(),
                value: OverrideValue::Property(PropertyValue::from(format!(
                    "V{}",
                    variant_count - 1
                ))),
            }],
            ..NodeRecord::default()
        });
    }
    let board_id = board.id.clone();
    nodes.push(board);

    let doc = make_doc_with_page("Wide Variants", vec![board_id], nodes);
    let result = project_to_inspector_v1(&doc, &BTreeMap::new(), &ProjectionOptions::default())
        .expect("wide variant scan stays bounded");
    assert_eq!(result.artboard_count, 1);
    assert!(result.warnings.iter().any(|w| w.contains("work budget")));
    validate_inspector_v1_json(result.json.as_bytes()).expect("valid");
}
