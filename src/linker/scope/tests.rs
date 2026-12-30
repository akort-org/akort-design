use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, InstanceOverride, LayerOverride,
    LayerVisualOverride, LinkOverride, LinkTarget, ModuleKind, NodeId, NodeKind, NodeRecord,
    OverrideValue, PageMeta, Paint, PaintKind, ParsedModule, PatternWords, PreservedFigData,
    ProjectManifest, SlotDecl, SlotFill, SourceId, SourceSpan, TextData, TextLink, TextStyle,
    UseDecl, VisualField, WireGuid, node_address, scoped_id,
};

use super::{localize_modules, scope_modules};

fn node(id: &str, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: SourceId::new(id).ok(),
        kind,
        name: id.to_owned(),
        ..NodeRecord::default()
    }
}

fn module(rel_path: &str, kind: ModuleKind, nodes: Vec<NodeRecord>) -> ParsedModule {
    let spans = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            (
                n.id.clone(),
                SourceSpan {
                    file: rel_path.to_owned(),
                    start_byte: i * 10,
                    end_byte: i * 10 + 5,
                    line: (i + 1) as u32,
                    col: 1,
                },
            )
        })
        .collect();
    ParsedModule {
        kind,
        rel_path: rel_path.to_owned(),
        document: AkDesignDocument {
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            ..AkDesignDocument::default()
        },
        spans,
        ..ParsedModule::default()
    }
}

#[test]
fn no_collision_returns_none() {
    let modules = BTreeMap::from([
        (
            "screens/home.akd".to_owned(),
            module(
                "screens/home.akd",
                ModuleKind::Screen,
                vec![node("home", NodeKind::Frame)],
            ),
        ),
        (
            "screens/settings.akd".to_owned(),
            module(
                "screens/settings.akd",
                ModuleKind::Screen,
                vec![node("settings", NodeKind::Frame)],
            ),
        ),
    ]);
    let res = scope_modules(&modules, &ProjectManifest::default(), None).expect("scope ok");
    assert!(res.is_none());
}

#[test]
fn synthetic_default_pages_never_collide() {
    let mut a = module(
        "screens/a.akd",
        ModuleKind::Screen,
        vec![node("a", NodeKind::Frame)],
    );
    a.document.pages.push(PageMeta {
        id: NodeId::new("page.default"),
        name: "Page 1".to_owned(),
        ..PageMeta::default()
    });
    let mut b = module(
        "screens/b.akd",
        ModuleKind::Screen,
        vec![node("b", NodeKind::Frame)],
    );
    b.document.pages.push(PageMeta {
        id: NodeId::new("page.default"),
        name: "Page 1".to_owned(),
        ..PageMeta::default()
    });
    let modules = BTreeMap::from([
        ("screens/a.akd".to_owned(), a),
        ("screens/b.akd".to_owned(), b),
    ]);
    assert!(
        scope_modules(&modules, &ProjectManifest::default(), None)
            .expect("scope ok")
            .is_none()
    );
}

#[test]
fn fig_wire_id_collision_is_a_hard_link_error() {
    let modules = BTreeMap::from([
        (
            "screens/a.akd".to_owned(),
            module(
                "screens/a.akd",
                ModuleKind::Screen,
                vec![node("12:34", NodeKind::Frame)],
            ),
        ),
        (
            "screens/b.akd".to_owned(),
            module(
                "screens/b.akd",
                ModuleKind::Screen,
                vec![node("12:34", NodeKind::Frame)],
            ),
        ),
    ]);
    let err = scope_modules(&modules, &ProjectManifest::default(), None)
        .expect_err("12:34 collision must fail")
        .to_string();
    assert!(err.contains("12:34"), "got: {err}");
    assert!(err.contains("screens/a.akd"), "got: {err}");
    assert!(err.contains("screens/b.akd"), "got: {err}");
}

#[test]
fn sidecar_known_id_keeps_bare_for_single_preserved_module_and_errors_otherwise() {
    let preserved = PreservedFigData {
        source_to_wire: BTreeMap::from([(NodeId::new("header"), WireGuid::new(1, 2))]),
        ..PreservedFigData::default()
    };

    let mut home = module(
        "screens/home.akd",
        ModuleKind::Screen,
        vec![node("header", NodeKind::Frame)],
    );
    home.preservation_ref = Some("preservation/fig-envelope.json".to_owned());
    let settings = module(
        "screens/settings.akd",
        ModuleKind::Screen,
        vec![node("header", NodeKind::Frame)],
    );

    let ok_modules = BTreeMap::from([
        ("screens/home.akd".to_owned(), home.clone()),
        ("screens/settings.akd".to_owned(), settings.clone()),
    ]);
    let scoped = scope_modules(&ok_modules, &ProjectManifest::default(), Some(&preserved))
        .expect("single preserved owner should succeed")
        .expect("collision must produce scoped output");
    assert!(
        scoped.modules["screens/home.akd"]
            .document
            .nodes
            .contains_key(&NodeId::new("header"))
    );
    assert!(
        scoped.modules["screens/settings.akd"]
            .document
            .nodes
            .contains_key(&scoped_id("header", "screens/settings.akd"))
    );

    let mut home_unpreserved = home.clone();
    home_unpreserved.preservation_ref = None;
    let zero_owners = BTreeMap::from([
        ("screens/home.akd".to_owned(), home_unpreserved),
        ("screens/settings.akd".to_owned(), settings.clone()),
    ]);
    let err_zero = scope_modules(&zero_owners, &ProjectManifest::default(), Some(&preserved))
        .expect_err("zero preserved owners must fail")
        .to_string();
    assert!(err_zero.contains("screens/home.akd"), "got: {err_zero}");
    assert!(err_zero.contains("screens/settings.akd"), "got: {err_zero}");
    assert!(err_zero.contains("rename"), "got: {err_zero}");

    let mut settings_preserved = settings;
    settings_preserved.preservation_ref = Some("preservation/fig-envelope.json".to_owned());
    let two_owners = BTreeMap::from([
        ("screens/home.akd".to_owned(), home),
        ("screens/settings.akd".to_owned(), settings_preserved),
    ]);
    let err_two = scope_modules(&two_owners, &ProjectManifest::default(), Some(&preserved))
        .expect_err("multiple preserved owners must fail")
        .to_string();
    assert!(err_two.contains("screens/home.akd"), "got: {err_two}");
    assert!(err_two.contains("screens/settings.akd"), "got: {err_two}");
    assert!(err_two.contains("rename"), "got: {err_two}");
}

#[test]
fn scope_and_localize_round_trip_with_cross_file_link_pattern_slot_and_overrides() {
    let mut btn_root = node("root", NodeKind::Component);
    btn_root.children = vec![NodeId::new("title")];
    let mut btn_title = node("title", NodeKind::Text);
    btn_title.parent = Some(NodeId::new("root"));
    let btn_mod = module(
        "components/button.akd",
        ModuleKind::Component,
        vec![btn_root, btn_title],
    );

    let mut card_root = node("header", NodeKind::Component);
    card_root.children = vec![NodeId::new("title"), NodeId::new("cta")];
    let mut card_title = node("title", NodeKind::Text);
    card_title.parent = Some(NodeId::new("header"));
    let mut card_cta = node("cta", NodeKind::Instance);
    card_cta.parent = Some(NodeId::new("header"));
    card_cta.component_id = Some(NodeId::new("btn.root"));
    let mut card_default = node("slot-item", NodeKind::Text);
    card_default.parent = Some(NodeId::new("header"));
    let mut card_mod = module(
        "components/card.akd",
        ModuleKind::Component,
        vec![card_root, card_title, card_cta, card_default],
    );
    card_mod.uses = vec![UseDecl {
        module_path: "components/button.akd".to_owned(),
        alias: "btn".to_owned(),
        span: None,
    }];
    card_mod.slots.insert(
        NodeId::new("header"),
        vec![SlotDecl {
            name: "body".to_owned(),
            default_children: vec![NodeId::new("slot-item")],
        }],
    );

    let mut home_root = node("header", NodeKind::Frame);
    home_root.is_artboard = true;
    home_root.children = vec![
        NodeId::new("title"),
        NodeId::new("card-inst"),
        NodeId::new("tile"),
    ];
    let mut home_title = node("title", NodeKind::Text);
    home_title.parent = Some(NodeId::new("header"));
    home_title.text = Some(TextData {
        content: "Go".to_owned(),
        default_style: TextStyle {
            link: Some(TextLink {
                target: LinkTarget::Node(NodeId::new(node_address("components/card.akd", "title"))),
                new_tab: false,
            }),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    home_title.fills = vec![Paint {
        kind: PaintKind::Pattern {
            raw: PatternWords::new("tile".to_owned()).into_raw(),
        },
        ..Paint::default()
    }];
    let mut card_inst = node("card-inst", NodeKind::Instance);
    card_inst.parent = Some(NodeId::new("header"));
    card_inst.component_id = Some(NodeId::new("card.header"));
    card_inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "title".to_owned(),
            value: OverrideValue::Text("Card Heading".to_owned()),
        },
        InstanceOverride {
            target_path: "cta/title".to_owned(),
            value: OverrideValue::Text("Click".to_owned()),
        },
        InstanceOverride {
            target_path: "title".to_owned(),
            value: OverrideValue::Layer(Box::new(LayerOverride {
                link: Some(LinkOverride::To(TextLink {
                    target: LinkTarget::Node(NodeId::new("title")),
                    new_tab: true,
                })),
                visual: Some(Box::new(LayerVisualOverride::new(vec![
                    VisualField::SlotContent("tile".into()),
                ]))),
                ..LayerOverride::default()
            })),
        },
    ];
    let mut home_tile = node("tile", NodeKind::Frame);
    home_tile.parent = Some(NodeId::new("header"));
    let fill_child = node("fill-title", NodeKind::Text);

    let mut home_mod = module(
        "screens/home.akd",
        ModuleKind::Screen,
        vec![home_root, home_title, card_inst, home_tile, fill_child],
    );
    home_mod.uses = vec![UseDecl {
        module_path: "components/card.akd".to_owned(),
        alias: "card".to_owned(),
        span: None,
    }];
    home_mod.slot_fills.insert(
        NodeId::new("card-inst"),
        vec![SlotFill {
            slot_name: "body".to_owned(),
            children: vec![NodeId::new("fill-title")],
        }],
    );
    home_mod.made_ids = vec![NodeId::new("header")];
    home_mod.document.code_connect.insert(
        "header".to_owned(),
        CodeConnectEntry {
            node_id: "header".to_owned(),
            source: "src/Home.tsx".to_owned(),
            component_name: "Home".to_owned(),
            label: CodeConnectLabel::React,
            prop_map: BTreeMap::new(),
        },
    );

    let mut settings_tile = node("tile", NodeKind::Frame);
    settings_tile.is_artboard = true;
    let settings_mod = module(
        "screens/settings.akd",
        ModuleKind::Screen,
        vec![settings_tile],
    );

    let originals = BTreeMap::from([
        ("components/button.akd".to_owned(), btn_mod),
        ("components/card.akd".to_owned(), card_mod),
        ("screens/home.akd".to_owned(), home_mod),
        ("screens/settings.akd".to_owned(), settings_mod),
    ]);

    let mut scoped = scope_modules(&originals, &ProjectManifest::default(), None)
        .expect("scope ok")
        .expect("collisions present");

    let scoped_home = &scoped.modules["screens/home.akd"];
    let inst = &scoped_home.document.nodes[&NodeId::new("card-inst")];
    assert_eq!(
        inst.instance_overrides[0].target_path,
        scoped_id("title", "components/card.akd").as_str()
    );
    assert_eq!(
        inst.instance_overrides[1].target_path,
        format!("cta/{}", scoped_id("title", "components/button.akd"))
    );
    let scoped_home_title = &scoped_home.document.nodes[&scoped_id("title", "screens/home.akd")];
    let link_target = scoped_home_title.link_nodes().next().expect("link target");
    assert_eq!(*link_target, scoped_id("title", "components/card.akd"));
    assert!(
        scoped_home
            .document
            .code_connect
            .contains_key(scoped_id("header", "screens/home.akd").as_str())
    );

    let report = localize_modules(&mut scoped.modules);
    assert!(
        report.renamed.is_empty(),
        "no renames expected: {:?}",
        report.renamed
    );
    for (path, mod_mut) in &scoped.modules {
        assert_eq!(
            mod_mut, &originals[path],
            "round-trip mismatch for `{path}`"
        );
    }
}

#[test]
fn component_root_and_variant_sibling_overrides_are_scoped() {
    let mut set_root = node("btn-set", NodeKind::ComponentSet);
    set_root.children = vec![NodeId::new("var-a"), NodeId::new("var-b")];
    let mut var_a = node("var-a", NodeKind::Component);
    var_a.name = "State=Default".to_owned();
    var_a.parent = Some(NodeId::new("btn-set"));
    var_a.children = vec![NodeId::new("label-a")];
    let mut label_a = node("label-a", NodeKind::Text);
    label_a.parent = Some(NodeId::new("var-a"));
    let mut var_b = node("var-b", NodeKind::Component);
    var_b.name = "State=Hover".to_owned();
    var_b.parent = Some(NodeId::new("btn-set"));
    var_b.children = vec![NodeId::new("title")];
    let mut label_b = node("title", NodeKind::Text);
    label_b.parent = Some(NodeId::new("var-b"));
    let btn_mod = module(
        "components/button.akd",
        ModuleKind::Component,
        vec![set_root, var_a, label_a, var_b, label_b],
    );

    let mut card_root = node("header", NodeKind::Component);
    card_root.children = vec![NodeId::new("cta")];
    let mut card_cta = node("cta", NodeKind::Instance);
    card_cta.parent = Some(NodeId::new("header"));
    card_cta.component_id = Some(NodeId::new("btn.var-a"));
    let mut card_mod = module(
        "components/card.akd",
        ModuleKind::Component,
        vec![card_root, card_cta],
    );
    card_mod.uses = vec![UseDecl {
        module_path: "components/button.akd".to_owned(),
        alias: "btn".to_owned(),
        span: None,
    }];

    let mut home_root = node("header", NodeKind::Frame);
    home_root.is_artboard = true;
    home_root.children = vec![
        NodeId::new("btn-inst"),
        NodeId::new("card-inst"),
        NodeId::new("title"),
        NodeId::new("var-a"),
        NodeId::new("var-b"),
        NodeId::new("btn-set"),
    ];
    let mut btn_inst = node("btn-inst", NodeKind::Instance);
    btn_inst.parent = Some(NodeId::new("header"));
    btn_inst.component_id = Some(NodeId::new("btn.var-a"));
    btn_inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "State".to_owned(),
            value: OverrideValue::Property(crate::ir::PropertyValue::String("Hover".to_owned())),
        },
        InstanceOverride {
            target_path: "var-a".to_owned(),
            value: OverrideValue::Opacity(0.5),
        },
        InstanceOverride {
            target_path: "btn-set".to_owned(),
            value: OverrideValue::Visible(true),
        },
        InstanceOverride {
            target_path: "var-b".to_owned(),
            value: OverrideValue::Opacity(0.8),
        },
        InstanceOverride {
            target_path: "title".to_owned(),
            value: OverrideValue::Text("Hovered".to_owned()),
        },
    ];
    let mut card_inst = node("card-inst", NodeKind::Instance);
    card_inst.parent = Some(NodeId::new("header"));
    card_inst.component_id = Some(NodeId::new("card.header"));
    card_inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "header".to_owned(),
            value: OverrideValue::Opacity(0.9),
        },
        InstanceOverride {
            target_path: "cta/var-a".to_owned(),
            value: OverrideValue::Opacity(0.7),
        },
        InstanceOverride {
            target_path: "cta/title".to_owned(),
            value: OverrideValue::Text("Nested Hover".to_owned()),
        },
    ];
    let mut home_title = node("title", NodeKind::Text);
    home_title.parent = Some(NodeId::new("header"));
    let mut home_var_a = node("var-a", NodeKind::Frame);
    home_var_a.parent = Some(NodeId::new("header"));
    let mut home_var_b = node("var-b", NodeKind::Frame);
    home_var_b.parent = Some(NodeId::new("header"));
    let mut home_set = node("btn-set", NodeKind::Frame);
    home_set.parent = Some(NodeId::new("header"));
    let mut home_mod = module(
        "screens/home.akd",
        ModuleKind::Screen,
        vec![
            home_root, btn_inst, card_inst, home_title, home_var_a, home_var_b, home_set,
        ],
    );
    home_mod.uses = vec![
        UseDecl {
            module_path: "components/button.akd".to_owned(),
            alias: "btn".to_owned(),
            span: None,
        },
        UseDecl {
            module_path: "components/card.akd".to_owned(),
            alias: "card".to_owned(),
            span: None,
        },
    ];

    let modules = BTreeMap::from([
        ("components/button.akd".to_owned(), btn_mod),
        ("components/card.akd".to_owned(), card_mod),
        ("screens/home.akd".to_owned(), home_mod),
    ]);
    let scoped = scope_modules(&modules, &ProjectManifest::default(), None)
        .expect("scope ok")
        .expect("collisions present");
    let scoped_home = &scoped.modules["screens/home.akd"];

    let scoped_btn = &scoped_home.document.nodes[&NodeId::new("btn-inst")];
    assert_eq!(scoped_btn.instance_overrides[0].target_path, "State");
    assert_eq!(
        scoped_btn.instance_overrides[1].target_path,
        scoped_id("var-a", "components/button.akd").as_str()
    );
    assert_eq!(
        scoped_btn.instance_overrides[2].target_path,
        scoped_id("btn-set", "components/button.akd").as_str()
    );
    assert_eq!(
        scoped_btn.instance_overrides[3].target_path,
        scoped_id("var-b", "components/button.akd").as_str()
    );
    assert_eq!(
        scoped_btn.instance_overrides[4].target_path,
        scoped_id("title", "components/button.akd").as_str()
    );

    let scoped_card = &scoped_home.document.nodes[&NodeId::new("card-inst")];
    assert_eq!(
        scoped_card.instance_overrides[0].target_path,
        scoped_id("header", "components/card.akd").as_str()
    );
    assert_eq!(
        scoped_card.instance_overrides[1].target_path,
        format!("cta/{}", scoped_id("var-a", "components/button.akd"))
    );
    assert_eq!(
        scoped_card.instance_overrides[2].target_path,
        format!("cta/{}", scoped_id("title", "components/button.akd"))
    );
}

#[test]
fn project_wide_localize_handles_moved_nodes_disambiguation_and_cross_file_refs() {
    let mut home_root = node("header", NodeKind::Frame);
    home_root.is_artboard = true;
    home_root.children = vec![NodeId::new("cta")];
    let mut home_cta = node("cta", NodeKind::Text);
    home_cta.parent = Some(NodeId::new("header"));
    home_cta.text = Some(TextData {
        content: "Jump".to_owned(),
        default_style: TextStyle {
            link: Some(TextLink {
                target: LinkTarget::Node(scoped_id("title", "screens/home.akd")),
                new_tab: false,
            }),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    home_cta.fills = vec![Paint {
        kind: PaintKind::Pattern {
            raw: PatternWords::new(scoped_id("title", "screens/settings.akd").0).into_raw(),
        },
        ..Paint::default()
    }];
    let mut home_mod = module(
        "screens/home.akd",
        ModuleKind::Screen,
        vec![home_root, home_cta],
    );
    home_mod.document.nodes = BTreeMap::from([
        (
            scoped_id("header", "screens/home.akd"),
            NodeRecord {
                id: scoped_id("header", "screens/home.akd"),
                children: vec![NodeId::new("cta")],
                ..node("header", NodeKind::Frame)
            },
        ),
        (
            NodeId::new("cta"),
            NodeRecord {
                parent: Some(scoped_id("header", "screens/home.akd")),
                ..home_mod.document.nodes[&NodeId::new("cta")].clone()
            },
        ),
    ]);

    let moved_from_home = NodeRecord {
        id: scoped_id("title", "screens/home.akd"),
        source_id: SourceId::new("title").ok(),
        parent: Some(scoped_id("header", "screens/settings.akd")),
        ..node("title", NodeKind::Text)
    };
    let own_settings_title = NodeRecord {
        id: scoped_id("title", "screens/settings.akd"),
        source_id: SourceId::new("title").ok(),
        parent: Some(scoped_id("header", "screens/settings.akd")),
        ..node("title", NodeKind::Text)
    };
    let settings_root = NodeRecord {
        id: scoped_id("header", "screens/settings.akd"),
        source_id: SourceId::new("header").ok(),
        is_artboard: true,
        children: vec![
            scoped_id("title", "screens/settings.akd"),
            scoped_id("title", "screens/home.akd"),
        ],
        ..node("header", NodeKind::Frame)
    };
    let mut settings_mod = module("screens/settings.akd", ModuleKind::Screen, vec![]);
    settings_mod.document.nodes = BTreeMap::from([
        (settings_root.id.clone(), settings_root),
        (own_settings_title.id.clone(), own_settings_title),
        (moved_from_home.id.clone(), moved_from_home),
    ]);

    let card_title = NodeRecord {
        id: scoped_id("title", "components/card.akd"),
        source_id: SourceId::new("title").ok(),
        ..node("title", NodeKind::Text)
    };
    let mut card_mod = module("components/card.akd", ModuleKind::Component, vec![]);
    card_mod.document.nodes = BTreeMap::from([(card_title.id.clone(), card_title)]);

    let mut modules = BTreeMap::from([
        ("components/card.akd".to_owned(), card_mod),
        ("screens/home.akd".to_owned(), home_mod),
        ("screens/settings.akd".to_owned(), settings_mod),
    ]);

    let report = localize_modules(&mut modules);
    assert_eq!(report.renamed.len(), 1);
    assert_eq!(report.renamed[0].rel_path, "screens/settings.akd");
    assert_eq!(
        report.renamed[0].old_id,
        scoped_id("title", "screens/home.akd")
    );
    assert_eq!(report.renamed[0].new_id, NodeId::new("title-2"));

    let settings_nodes = &modules["screens/settings.akd"].document.nodes;
    assert!(settings_nodes.contains_key(&NodeId::new("title")));
    assert_eq!(
        settings_nodes[&NodeId::new("title-2")]
            .source_id
            .as_ref()
            .map(SourceId::as_str),
        Some("title-2")
    );
    assert_eq!(
        settings_nodes[&NodeId::new("header")].children,
        vec![NodeId::new("title"), NodeId::new("title-2")]
    );

    let cta = &modules["screens/home.akd"].document.nodes[&NodeId::new("cta")];
    assert_eq!(cta.link_nodes().next(), Some(&NodeId::new("title-2")));
    let PaintKind::Pattern { raw } = &cta.fills[0].kind else {
        panic!("expected pattern fill");
    };
    assert_eq!(
        raw.metadata
            .as_ref()
            .and_then(|m| m.get(crate::ir::PATTERN_SOURCE))
            .and_then(crate::ir::PropertyValue::as_str),
        Some("screens/settings.akd#title")
    );
    assert_eq!(
        report.format_manifest_id(scoped_id("header", "screens/home.akd").as_str()),
        "screens/home.akd#header"
    );
    assert_eq!(report.format_manifest_id("cta"), "cta");
}

#[test]
fn ambiguous_cross_file_link_target_errors_with_sorted_addresses() {
    let a = module(
        "screens/a.akd",
        ModuleKind::Screen,
        vec![node("target", NodeKind::Frame)],
    );
    let b = module(
        "screens/b.akd",
        ModuleKind::Screen,
        vec![node("target", NodeKind::Frame)],
    );
    let mut c_text = node("cta", NodeKind::Text);
    c_text.text = Some(TextData {
        content: "Jump".to_owned(),
        default_style: TextStyle {
            link: Some(TextLink {
                target: LinkTarget::Node(NodeId::new("target")),
                new_tab: false,
            }),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    let c = module("screens/c.akd", ModuleKind::Screen, vec![c_text]);

    let modules = BTreeMap::from([
        ("screens/a.akd".to_owned(), a),
        ("screens/b.akd".to_owned(), b),
        ("screens/c.akd".to_owned(), c),
    ]);
    let err = scope_modules(&modules, &ProjectManifest::default(), None)
        .expect_err("ambiguous cross-file link must fail")
        .to_string();
    assert!(err.contains("screens/a.akd#target"), "got: {err}");
    assert!(err.contains("screens/b.akd#target"), "got: {err}");
}
