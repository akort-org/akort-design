use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, InstanceOverride, ModuleKind, NodeId, NodeKind, OverrideValue, PageMeta,
    ParseMode, ParsedModule, PropertyValue, SlotDecl, SlotFill, TextData, UseDecl,
};
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use tempfile::TempDir;

use crate::common::{
    JsonMockParser, make_artboard, make_button_component_module, make_card_component_module,
    make_node, make_tokens_module, write_module,
};

#[test]
fn named_slot_substitution_and_unknown_slot_rejection() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"slots-test\"\n")
        .expect("manifest");
    write_module(&fs, "tokens/base.akdesign", &make_tokens_module());
    write_module(
        &fs,
        "components/button.akdesign",
        &make_button_component_module(),
    );
    write_module(
        &fs,
        "components/card.akdesign",
        &make_card_component_module(),
    );

    let mut board = make_artboard("home.board", "Home");
    board.children = vec![NodeId::new("home.card")];

    let mut inst = make_node("home.card", NodeKind::Instance, "Card Instance");
    inst.parent = Some(NodeId::new("home.board"));
    inst.component_id = Some(NodeId::new("card.Card"));

    let mut custom_body = make_node("home.custom-body", NodeKind::Text, "Custom Body");
    custom_body.text = Some(TextData {
        content: "Injected Body".to_owned(),
        ..Default::default()
    });

    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "components/card.akdesign".to_owned(),
            alias: "card".to_owned(),
            span: None,
        }],
        slot_fills: BTreeMap::from([(
            NodeId::new("home.card"),
            vec![SlotFill {
                slot_name: "body".to_owned(),
                children: vec![NodeId::new("home.custom-body")],
            }],
        )]),
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (board.id.clone(), board.clone()),
                (inst.id.clone(), inst.clone()),
                (custom_body.id.clone(), custom_body.clone()),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load slots project");
    let linked = link_project(graph).expect("link slots project");

    let linked_inst = linked
        .document
        .nodes
        .get(&NodeId::new("home.card"))
        .expect("card instance");
    assert_eq!(linked_inst.children, vec![NodeId::new("home.custom-body")]);
    assert!(
        !linked
            .document
            .nodes
            .keys()
            .any(|id| id.as_str().contains(".slot.")),
        "linker must not synthesize colliding .slot. node ids"
    );

    let body_child = linked
        .document
        .nodes
        .get(&NodeId::new("home.custom-body"))
        .expect("filled body child");
    assert_eq!(body_child.slot_name.as_deref(), Some("body"));
    assert_eq!(body_child.parent, Some(NodeId::new("home.card")));

    let comp_def = linked
        .document
        .nodes
        .get(&NodeId::new("card.root"))
        .expect("card component");
    assert!(
        comp_def
            .children
            .contains(&NodeId::new("card.default-header"))
    );
    assert!(
        comp_def
            .children
            .contains(&NodeId::new("card.default-body"))
    );
    assert_eq!(
        linked
            .document
            .nodes
            .get(&NodeId::new("card.default-header"))
            .and_then(|n| n.slot_name.as_deref()),
        Some("header")
    );
    assert_eq!(
        linked
            .document
            .nodes
            .get(&NodeId::new("card.default-body"))
            .and_then(|n| n.slot_name.as_deref()),
        Some("body")
    );

    let expanded =
        akort_design::scene::expand_scene(&linked.document, &linked.document.pages[0].id)
            .expect("expand scene with slots");
    let card_occ = expanded
        .values()
        .find(|occ| occ.source_node_id == NodeId::new("home.card"))
        .expect("expanded card instance");
    let expanded_texts: Vec<(&str, Option<&str>)> = card_occ
        .children
        .iter()
        .filter_map(|cid| expanded.get(cid))
        .filter_map(|occ| {
            occ.effective_node
                .text
                .as_ref()
                .map(|t| (t.content.as_str(), occ.effective_node.slot_name.as_deref()))
        })
        .collect();
    assert!(
        expanded_texts.contains(&("Default Header", Some("header"))),
        "unfilled header slot must expand to component default; got {expanded_texts:?}"
    );
    assert!(
        expanded_texts.contains(&("Injected Body", Some("body"))),
        "filled body slot must expand to instance fill; got {expanded_texts:?}"
    );
    assert!(
        !expanded_texts
            .iter()
            .any(|(content, _)| *content == "Default Body"),
        "filled body slot must replace component default; got {expanded_texts:?}"
    );

    let bad_screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "components/card.akdesign".to_owned(),
            alias: "card".to_owned(),
            span: None,
        }],
        slot_fills: BTreeMap::from([(
            NodeId::new("home.card"),
            vec![SlotFill {
                slot_name: "nonexistent".to_owned(),
                children: vec![NodeId::new("home.custom-body")],
            }],
        )]),
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (board.id.clone(), board.clone()),
                (inst.id.clone(), inst.clone()),
                (custom_body.id.clone(), custom_body.clone()),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/bad_slot.akdesign", &bad_screen);
    let bad_graph =
        load_project_graph(&fs, &parser, "screens/bad_slot.akdesign", ParseMode::Strict)
            .expect("load bad slot graph");
    assert!(matches!(link_project(bad_graph), Err(DesignError::Link(_))));

    let dup_screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "components/card.akdesign".to_owned(),
            alias: "card".to_owned(),
            span: None,
        }],
        slot_fills: BTreeMap::from([(
            NodeId::new("home.card"),
            vec![
                SlotFill {
                    slot_name: "body".to_owned(),
                    children: vec![NodeId::new("home.custom-body")],
                },
                SlotFill {
                    slot_name: "body".to_owned(),
                    children: vec![NodeId::new("home.custom-body")],
                },
            ],
        )]),
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (board.id.clone(), board.clone()),
                (inst.id.clone(), inst.clone()),
                (custom_body.id.clone(), custom_body.clone()),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/dup_slot.akdesign", &dup_screen);
    let dup_graph =
        load_project_graph(&fs, &parser, "screens/dup_slot.akdesign", ParseMode::Strict)
            .expect("load dup slot graph");
    assert!(matches!(link_project(dup_graph), Err(DesignError::Link(_))));

    let mut bad_inline_inst = inst;
    bad_inline_inst.children = vec![NodeId::new("home.custom-body")];
    let mut bad_inline_child = custom_body;
    bad_inline_child.parent = Some(NodeId::new("home.card"));
    bad_inline_child.slot_name = Some("ghost".to_owned());
    let bad_inline_screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "components/card.akdesign".to_owned(),
            alias: "card".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (board.id.clone(), board),
                (bad_inline_inst.id.clone(), bad_inline_inst),
                (bad_inline_child.id.clone(), bad_inline_child),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/bad_inline_slot.akdesign", &bad_inline_screen);
    let bad_inline_graph = load_project_graph(
        &fs,
        &parser,
        "screens/bad_inline_slot.akdesign",
        ParseMode::Strict,
    )
    .expect("load bad inline slot graph");
    assert!(matches!(
        link_project(bad_inline_graph),
        Err(DesignError::Link(_))
    ));
}

#[test]
fn empty_slot_fill_records_override_and_omits_default_on_expand() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"empty-slot-test\"\n")
        .expect("manifest");
    write_module(&fs, "tokens/base.akdesign", &make_tokens_module());
    write_module(
        &fs,
        "components/button.akdesign",
        &make_button_component_module(),
    );
    write_module(
        &fs,
        "components/card.akdesign",
        &make_card_component_module(),
    );

    let mut board = make_artboard("home.board", "Home");
    board.children = vec![NodeId::new("home.card")];

    let mut inst = make_node("home.card", NodeKind::Instance, "Card Instance");
    inst.parent = Some(NodeId::new("home.board"));
    inst.component_id = Some(NodeId::new("card.Card"));
    let authored_override = InstanceOverride {
        target_path: "slot:body".to_owned(),
        value: OverrideValue::Property(PropertyValue::from("Large")),
    };
    inst.instance_overrides = vec![authored_override.clone()];

    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "components/card.akdesign".to_owned(),
            alias: "card".to_owned(),
            span: None,
        }],
        slot_fills: BTreeMap::from([(
            NodeId::new("home.card"),
            vec![SlotFill {
                slot_name: "body".to_owned(),
                children: Vec::new(),
            }],
        )]),
        document: AkDesignDocument {
            nodes: BTreeMap::from([(board.id.clone(), board), (inst.id.clone(), inst)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load empty slot graph");
    let linked = link_project(graph).expect("link empty slot project");

    let linked_inst = linked
        .document
        .nodes
        .get(&NodeId::new("home.card"))
        .expect("card instance");
    assert!(linked_inst.children.is_empty());
    assert!(
        linked_inst.instance_overrides.contains(&authored_override),
        "authored slot:body override must remain intact"
    );
    assert!(
        linked_inst.instance_overrides.contains(&InstanceOverride {
            target_path: "__akort_empty_slot__:body".to_owned(),
            value: OverrideValue::Property(PropertyValue::Array(Vec::new())),
        }),
        "empty slot fill must record sentinel __akort_empty_slot__:body override marker"
    );

    let expanded =
        akort_design::scene::expand_scene(&linked.document, &linked.document.pages[0].id)
            .expect("expand scene with empty slot fill");
    let card_occ = expanded
        .values()
        .find(|occ| occ.source_node_id == NodeId::new("home.card"))
        .expect("expanded card instance");
    let expanded_children: Vec<&akort_design::ir::ExpandedInstance> = card_occ
        .children
        .iter()
        .filter_map(|cid| expanded.get(cid))
        .collect();
    assert!(
        expanded_children
            .iter()
            .any(|occ| occ.source_node_id == NodeId::new("card.default-header")),
        "unfilled header slot must still expand to component default"
    );
    assert!(
        !expanded_children
            .iter()
            .any(|occ| occ.source_node_id == NodeId::new("card.default-body")),
        "explicitly emptied body slot must omit card.default-body on expand"
    );
}

#[test]
fn empty_slot_declared_in_nested_frame_anchors_position_and_expands_in_container() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"nested-empty-slot-test\"\n")
        .expect("manifest");

    let mut card = make_node("card.root", NodeKind::Component, "Card");
    card.children = vec![NodeId::new("card.body-wrap")];

    let mut body_wrap = make_node("card.body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("card.root"));
    body_wrap.children = vec![
        NodeId::new("card.default-header"),
        NodeId::new("card.default-footer"),
    ];

    let mut default_header = make_node("card.default-header", NodeKind::Text, "Default Header");
    default_header.parent = Some(NodeId::new("card.body-wrap"));
    default_header.order_key = "H".to_owned();
    default_header.text = Some(TextData {
        content: "Default Header".to_owned(),
        ..Default::default()
    });

    let mut default_footer = make_node("card.default-footer", NodeKind::Text, "Default Footer");
    default_footer.parent = Some(NodeId::new("card.body-wrap"));
    default_footer.order_key = "X".to_owned();
    default_footer.text = Some(TextData {
        content: "Default Footer".to_owned(),
        ..Default::default()
    });

    let comp_mod = ParsedModule {
        kind: ModuleKind::Component,
        slots: BTreeMap::from([(
            NodeId::new("card.body-wrap"),
            vec![
                SlotDecl {
                    name: "header".to_owned(),
                    default_children: vec![NodeId::new("card.default-header")],
                },
                SlotDecl {
                    name: "body".to_owned(),
                    default_children: Vec::new(),
                },
                SlotDecl {
                    name: "footer".to_owned(),
                    default_children: vec![NodeId::new("card.default-footer")],
                },
            ],
        )]),
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (card.id.clone(), card),
                (body_wrap.id.clone(), body_wrap),
                (default_header.id.clone(), default_header),
                (default_footer.id.clone(), default_footer),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "components/card.akdesign", &comp_mod);

    let mut board = make_artboard("home.board", "Home");
    board.children = vec![
        NodeId::new("home.card-filled"),
        NodeId::new("home.card-unfilled"),
    ];

    let mut inst_filled = make_node("home.card-filled", NodeKind::Instance, "Filled Card");
    inst_filled.parent = Some(NodeId::new("home.board"));
    inst_filled.component_id = Some(NodeId::new("card::Card"));

    let mut inst_unfilled = make_node("home.card-unfilled", NodeKind::Instance, "Unfilled Card");
    inst_unfilled.parent = Some(NodeId::new("home.board"));
    inst_unfilled.component_id = Some(NodeId::new("card::Card"));

    let mut custom_body = make_node("home.custom-body", NodeKind::Text, "Custom Body");
    custom_body.text = Some(TextData {
        content: "Injected Body".to_owned(),
        ..Default::default()
    });

    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "components/card.akdesign".to_owned(),
            alias: "card".to_owned(),
            span: None,
        }],
        slot_fills: BTreeMap::from([(
            NodeId::new("home.card-filled"),
            vec![SlotFill {
                slot_name: "body".to_owned(),
                children: vec![NodeId::new("home.custom-body")],
            }],
        )]),
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (board.id.clone(), board),
                (inst_filled.id.clone(), inst_filled),
                (inst_unfilled.id.clone(), inst_unfilled),
                (custom_body.id.clone(), custom_body),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load nested empty slot graph");
    let linked = link_project(graph).expect("link nested empty slot project");

    let linked_wrap = linked
        .document
        .nodes
        .get(&NodeId::new("card.body-wrap"))
        .expect("linked body-wrap");
    let anchor_target = format!(
        "{}body",
        akort_design::scene::tree::SLOT_ANCHOR_OVERRIDE_PREFIX
    );
    let anchor_key = linked_wrap
        .instance_overrides
        .iter()
        .find_map(|ov| {
            if ov.target_path == anchor_target {
                match &ov.value {
                    OverrideValue::Property(PropertyValue::String(k)) => Some(k.as_str()),
                    _ => None,
                }
            } else {
                None
            }
        })
        .expect("linked card.body-wrap must preserve __akort_slot_anchor__:body override");
    assert!(
        akort_design::scene::is_valid_order_key(anchor_key),
        "anchor key must be a valid fractional order key, got {anchor_key:?}"
    );
    assert!(
        "H" < anchor_key && anchor_key < "X",
        "anchor key {anchor_key:?} must sort strictly between \"H\" and \"X\""
    );

    let expanded =
        akort_design::scene::expand_scene(&linked.document, &linked.document.pages[0].id)
            .expect("expand scene with nested empty slot");

    let filled_root_occ = akort_design::ir::OccurrenceId::new("home.board/home.card-filled");
    let filled_wrap_occ =
        akort_design::ir::OccurrenceId::new("home.board/home.card-filled/card.body-wrap");
    assert_eq!(
        expanded[&filled_root_occ].children,
        vec![filled_wrap_occ.clone()],
        "filled empty slot must not leak to the instance root"
    );
    assert_eq!(
        expanded[&filled_wrap_occ].children,
        vec![
            akort_design::ir::OccurrenceId::new(
                "home.board/home.card-filled/card.body-wrap/card.default-header"
            ),
            akort_design::ir::OccurrenceId::new(
                "home.board/home.card-filled/card.body-wrap/home.custom-body"
            ),
            akort_design::ir::OccurrenceId::new(
                "home.board/home.card-filled/card.body-wrap/card.default-footer"
            ),
        ]
    );

    let unfilled_root_occ = akort_design::ir::OccurrenceId::new("home.board/home.card-unfilled");
    let unfilled_wrap_occ =
        akort_design::ir::OccurrenceId::new("home.board/home.card-unfilled/card.body-wrap");
    assert_eq!(
        expanded[&unfilled_root_occ].children,
        vec![unfilled_wrap_occ.clone()]
    );
    assert_eq!(
        expanded[&unfilled_wrap_occ].children,
        vec![
            akort_design::ir::OccurrenceId::new(
                "home.board/home.card-unfilled/card.body-wrap/card.default-header"
            ),
            akort_design::ir::OccurrenceId::new(
                "home.board/home.card-unfilled/card.body-wrap/card.default-footer"
            ),
        ]
    );
}

#[test]
fn page_inline_instance_does_not_steal_component_ownership() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    let manifest_toml = r#"
name = "ownership-test"
pages = ["pages/app.akdesign", "pages/library.akdesign"]

[page_root_order]
"pages/library.akdesign" = ["lib.btn-inst", "comp.ref-card", "comp.btn"]
"#;
    fs.write_atomic(MANIFEST_FILE, manifest_toml.as_bytes())
        .expect("manifest");

    let btn_comp = make_node("comp.btn", NodeKind::Component, "Button");
    let btn_mod = ParsedModule {
        kind: ModuleKind::Component,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(btn_comp.id.clone(), btn_comp)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "components/button.akdesign", &btn_mod);

    let mut btn_inst = make_node("app.btn-inst", NodeKind::Instance, "App Button");
    btn_inst.component_id = Some(NodeId::new("btn::Button"));
    let app_page = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![UseDecl {
            module_path: "components/button.akdesign".to_owned(),
            alias: "btn".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.app"),
                name: "App".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("app.btn-inst")],
            }],
            nodes: BTreeMap::from([(btn_inst.id.clone(), btn_inst)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/app.akdesign", &app_page);

    let library_page = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![UseDecl {
            module_path: "components/button.akdesign".to_owned(),
            alias: "btn".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.library"),
                name: "Library".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/library.akdesign", &library_page);

    let graph = load_project_graph(&fs, &parser, MANIFEST_FILE, ParseMode::Strict)
        .expect("load ownership graph");
    let linked = link_project(graph).expect("link ownership project");

    assert_eq!(linked.document.pages.len(), 2);
    assert_eq!(linked.document.pages[0].id, NodeId::new("page.app"));
    assert_eq!(
        linked.document.pages[0].root_children,
        vec![NodeId::new("app.btn-inst")]
    );
    assert_eq!(linked.document.pages[1].id, NodeId::new("page.library"));
    assert_eq!(
        linked.document.pages[1].root_children,
        vec![NodeId::new("comp.btn")]
    );

    let single_graph = load_project_graph(&fs, &parser, "pages/app.akdesign", ParseMode::Strict)
        .expect("load single app page");
    let single_linked = link_project(single_graph).expect("link single app page");
    assert_eq!(
        single_linked.document.pages[0].root_children,
        vec![NodeId::new("app.btn-inst")]
    );

    let mut app_ref_inst = make_node("app.ref-btn-inst", NodeKind::Instance, "App Ref Button");
    app_ref_inst.component_id = Some(NodeId::new("ref_button::Button"));
    let app_ref_page = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![UseDecl {
            module_path: "components/button.akdesign".to_owned(),
            alias: "ref_button".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.app"),
                name: "App".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("app.ref-btn-inst")],
            }],
            nodes: BTreeMap::from([(app_ref_inst.id.clone(), app_ref_inst)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/app.akdesign", &app_ref_page);

    let mut lib_inst = make_node("lib.btn-inst", NodeKind::Instance, "Library Button Preview");
    lib_inst.component_id = Some(NodeId::new("button::Button"));
    let ref_card_comp = make_node("comp.ref-card", NodeKind::Component, "RefCard");
    let ref_card_mod = ParsedModule {
        kind: ModuleKind::Component,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(ref_card_comp.id.clone(), ref_card_comp)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "components/ref-card.akdesign", &ref_card_mod);

    let lib_with_inst_page = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![
            UseDecl {
                module_path: "components/button.akdesign".to_owned(),
                alias: "button".to_owned(),
                span: None,
            },
            UseDecl {
                module_path: "components/ref-card.akdesign".to_owned(),
                alias: "ref-card".to_owned(),
                span: None,
            },
        ],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.library"),
                name: "Library".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("lib.btn-inst")],
            }],
            nodes: BTreeMap::from([(lib_inst.id.clone(), lib_inst)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/library.akdesign", &lib_with_inst_page);

    let both_inst_graph = load_project_graph(&fs, &parser, MANIFEST_FILE, ParseMode::Strict)
        .expect("load both-instanced graph");
    let both_inst_linked = link_project(both_inst_graph).expect("link both-instanced project");
    assert_eq!(
        both_inst_linked.document.pages[0].root_children,
        vec![NodeId::new("app.ref-btn-inst")]
    );
    assert_eq!(
        both_inst_linked.document.pages[1].root_children,
        vec![
            NodeId::new("lib.btn-inst"),
            NodeId::new("comp.ref-card"),
            NodeId::new("comp.btn"),
        ]
    );

    let ref_only_graph = load_project_graph(&fs, &parser, "pages/app.akdesign", ParseMode::Strict)
        .expect("load ref-only app page");
    let ref_only_linked = link_project(ref_only_graph).expect("link ref-only app page");
    assert_eq!(
        ref_only_linked.document.pages[0].root_children,
        vec![NodeId::new("app.ref-btn-inst")]
    );
    assert!(
        ref_only_linked
            .document
            .nodes
            .contains_key(&NodeId::new("comp.btn"))
    );
}
