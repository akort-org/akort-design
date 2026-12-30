use std::collections::BTreeMap;

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, FoundNode, InstanceOverride, LinkTarget,
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind, ParseMode,
    ParsedModule, PreservedFigData, PropertyValue, SlotDecl, SlotFill, SourceId, SourceSpan,
    TextData, TextLink, TextStyle, UnknownPaintRaw, UseDecl, node_address, scoped_id,
};
use akort_design::lang::AkDesignParser;
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, link_project, load_project_graph,
};
use akort_design::scene::{expand_scene, validate_tree};
use akort_design::traits::DesignParser;
use tempfile::TempDir;

use crate::common::{
    JsonMockParser, make_artboard, make_node, setup_valid_split_project, write_module,
};

fn write_manifest(fs: &dyn WorkspaceFs, extra: &str) {
    let body = format!(
        "name = \"scoped-demo\"\n\n[rules]\nstrict_ids = true\nmax_artboards_per_screen = 1\nrequire_tokens = false\n{extra}"
    );
    fs.write_atomic(MANIFEST_FILE, body.as_bytes())
        .expect("write manifest");
}

fn mod_with(kind: ModuleKind, nodes: Vec<NodeRecord>, uses: Vec<(&str, &str)>) -> ParsedModule {
    ParsedModule {
        kind,
        uses: uses
            .into_iter()
            .map(|(module_path, alias)| UseDecl {
                module_path: module_path.to_owned(),
                alias: alias.to_owned(),
                span: None,
            })
            .collect(),
        document: AkDesignDocument {
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            ..AkDesignDocument::default()
        },
        ..ParsedModule::default()
    }
}

fn text_node(id: &str, parent: Option<&str>, content: &str) -> NodeRecord {
    let mut n = make_node(id, NodeKind::Text, id);
    n.parent = parent.map(NodeId::new);
    n.text = Some(TextData {
        content: content.to_owned(),
        ..TextData::default()
    });
    n
}

fn span(file: &str, line: u32) -> SourceSpan {
    SourceSpan {
        file: file.to_owned(),
        start_byte: (line as usize) * 10,
        end_byte: (line as usize) * 10 + 5,
        line,
        col: 1,
    }
}

fn build_home_settings_card_project(fs: &dyn WorkspaceFs) {
    write_manifest(fs, "");

    let mut card_header = make_node("header", NodeKind::Component, "CardHeader");
    card_header.children = vec![NodeId::new("title")];
    let card_title = text_node("title", Some("header"), "Default Card");
    let mut card = mod_with(ModuleKind::Component, vec![card_header, card_title], vec![]);
    card.spans = BTreeMap::from([
        (NodeId::new("header"), span("components/card.akd", 2)),
        (NodeId::new("title"), span("components/card.akd", 3)),
    ]);
    write_module(fs, "components/card.akd", &card);

    let make_screen = |path: &str, comp_ref: &str, label: &str, unique_id: &str| {
        let mut screen_header = make_artboard("header", "ScreenHeader");
        screen_header.children = vec![
            NodeId::new("title"),
            NodeId::new("card-inst"),
            NodeId::new(unique_id),
        ];
        let own_title = text_node("title", Some("header"), label);
        let mut card_inst = make_node("card-inst", NodeKind::Instance, "CardInst");
        card_inst.parent = Some(NodeId::new("header"));
        card_inst.component_id = Some(NodeId::new(comp_ref));
        let mut unique = make_node(unique_id, NodeKind::Frame, unique_id);
        unique.parent = Some(NodeId::new("header"));

        let mut screen = mod_with(
            ModuleKind::Screen,
            vec![screen_header, own_title, card_inst, unique],
            vec![("components/card.akd", "card")],
        );
        screen.document.code_connect.insert(
            "header".to_owned(),
            CodeConnectEntry {
                node_id: "header".to_owned(),
                source: format!("src/{unique_id}.tsx"),
                component_name: unique_id.to_owned(),
                label: CodeConnectLabel::React,
                prop_map: BTreeMap::new(),
            },
        );
        screen.spans = BTreeMap::from([
            (NodeId::new("header"), span(path, 4)),
            (NodeId::new("title"), span(path, 5)),
        ]);
        screen
    };

    write_module(
        fs,
        "screens/home.akd",
        &make_screen("screens/home.akd", "card.header", "Home", "home-only"),
    );
    write_module(
        fs,
        "screens/settings.akd",
        &make_screen(
            "screens/settings.akd",
            "card::header",
            "Settings",
            "settings-only",
        ),
    );
}

#[test]
fn colliding_ids_across_screens_and_component_link_cleanly_with_spans_and_code_connect() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    build_home_settings_card_project(&fs);

    let linked = link_project(
        load_project_graph(&fs, &JsonMockParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("load project"),
    )
    .expect("link project");
    validate_tree(&linked.document).expect("linked tree valid");

    let card_header_id = scoped_id("header", "components/card.akd");
    let card_title_id = scoped_id("title", "components/card.akd");
    let home_header_id = scoped_id("header", "screens/home.akd");
    let home_title_id = scoped_id("title", "screens/home.akd");
    let home_inst_id = scoped_id("card-inst", "screens/home.akd");
    let settings_header_id = scoped_id("header", "screens/settings.akd");
    let settings_title_id = scoped_id("title", "screens/settings.akd");
    let settings_inst_id = scoped_id("card-inst", "screens/settings.akd");

    for id in [
        &card_header_id,
        &card_title_id,
        &home_header_id,
        &home_title_id,
        &home_inst_id,
        &settings_header_id,
        &settings_title_id,
        &settings_inst_id,
        &NodeId::new("home-only"),
        &NodeId::new("settings-only"),
    ] {
        assert!(linked.document.nodes.contains_key(id), "missing `{id}`");
    }
    assert_eq!(linked.document.nodes.len(), 10);
    assert_eq!(
        linked.document.nodes[&home_inst_id].component_id.as_ref(),
        Some(&card_header_id)
    );
    assert_eq!(
        linked.document.nodes[&settings_inst_id]
            .component_id
            .as_ref(),
        Some(&card_header_id)
    );
    assert_eq!(
        linked.document.nodes[&home_title_id].parent.as_ref(),
        Some(&home_header_id)
    );
    assert_eq!(
        linked.document.nodes[&card_title_id].parent.as_ref(),
        Some(&card_header_id)
    );
    assert_eq!(
        linked.document.nodes[&home_header_id]
            .source_id
            .as_ref()
            .map(SourceId::as_str),
        Some("header")
    );
    assert_eq!(linked.source_index.node_to_file[&home_header_id].line, 4);
    assert_eq!(linked.source_index.node_to_file[&card_header_id].line, 2);
    assert_eq!(
        linked
            .source_index
            .component_files
            .get(card_header_id.as_str())
            .map(String::as_str),
        Some("components/card.akd")
    );
    assert!(
        linked
            .document
            .code_connect
            .contains_key(home_header_id.as_str())
    );
    assert!(
        linked
            .document
            .code_connect
            .contains_key(settings_header_id.as_str())
    );
    assert!(
        linked.graph.modules["screens/home.akd"]
            .parsed
            .document
            .nodes
            .contains_key(&NodeId::new("header"))
    );
    assert!(
        !linked.graph.modules["screens/home.akd"]
            .parsed
            .document
            .nodes
            .contains_key(&home_header_id)
    );
}

#[test]
fn overrides_nested_component_paths_component_swap_and_slot_fill_resolve_accurately() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    write_manifest(&fs, "");

    let write_btn = |path: &str, name: &str, text: &str| {
        let mut root = make_node("root", NodeKind::Component, name);
        root.children = vec![NodeId::new("title")];
        write_module(
            &fs,
            path,
            &mod_with(
                ModuleKind::Component,
                vec![root, text_node("title", Some("root"), text)],
                vec![],
            ),
        );
    };
    write_btn("components/button.akd", "Button", "Default Btn");
    write_btn("components/alt-button.akd", "AltButton", "Default Alt");

    let mut card_root = make_node("root", NodeKind::Component, "Card");
    card_root.children = vec![
        NodeId::new("title"),
        NodeId::new("cta"),
        NodeId::new("swap-cta"),
        NodeId::new("body-item"),
    ];
    let mut card_cta = make_node("cta", NodeKind::Instance, "CTA");
    card_cta.parent = Some(NodeId::new("root"));
    card_cta.component_id = Some(NodeId::new("btn.root"));
    let mut card_swap = make_node("swap-cta", NodeKind::Instance, "SwapCTA");
    card_swap.parent = Some(NodeId::new("root"));
    card_swap.component_id = Some(NodeId::new("btn.root"));
    let mut card = mod_with(
        ModuleKind::Component,
        vec![
            card_root,
            text_node("title", Some("root"), "Card Default"),
            card_cta,
            card_swap,
            text_node("body-item", Some("root"), "Default Slot"),
        ],
        vec![("components/button.akd", "btn")],
    );
    card.slots.insert(
        NodeId::new("root"),
        vec![SlotDecl {
            name: "body".to_owned(),
            default_children: vec![NodeId::new("body-item")],
        }],
    );
    write_module(&fs, "components/card.akd", &card);

    let mut home = make_artboard("root", "Home");
    home.children = vec![NodeId::new("title"), NodeId::new("card-inst")];
    let mut card_inst = make_node("card-inst", NodeKind::Instance, "HeroCard");
    card_inst.parent = Some(NodeId::new("root"));
    card_inst.component_id = Some(NodeId::new("card.root"));
    card_inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "title".to_owned(),
            value: OverrideValue::Text("Overridden Card Title".to_owned()),
        },
        InstanceOverride {
            target_path: "cta/title".to_owned(),
            value: OverrideValue::Text("Overridden Button Title".to_owned()),
        },
        InstanceOverride {
            target_path: "swap-cta".to_owned(),
            value: OverrideValue::ComponentSwap(NodeId::new("alt.root")),
        },
        InstanceOverride {
            target_path: "swap-cta/title".to_owned(),
            value: OverrideValue::Text("Overridden Swapped Title".to_owned()),
        },
    ];
    let mut home_mod = mod_with(
        ModuleKind::Screen,
        vec![
            home,
            text_node("title", Some("root"), "Screen Own Title"),
            card_inst,
            text_node("body-item", None, "Custom Slot Fill"),
        ],
        vec![
            ("components/card.akd", "card"),
            ("components/alt-button.akd", "alt"),
        ],
    );
    home_mod.slot_fills.insert(
        NodeId::new("card-inst"),
        vec![SlotFill {
            slot_name: "body".to_owned(),
            children: vec![NodeId::new("body-item")],
        }],
    );
    write_module(&fs, "screens/home.akd", &home_mod);

    let linked = link_project(
        load_project_graph(&fs, &JsonMockParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("load project"),
    )
    .expect("link project");
    validate_tree(&linked.document).expect("tree valid");

    let expanded =
        expand_scene(&linked.document, &linked.document.pages[0].id).expect("expand scene");
    let find_text = |contains: &str, suffix: &NodeId| {
        expanded
            .iter()
            .find(|(occ, _)| {
                (contains.is_empty() || occ.as_str().contains(contains))
                    && occ.as_str().ends_with(suffix.as_str())
            })
            .and_then(|(_, inst)| inst.effective_node.text.as_ref())
            .map(|t| t.content.as_str())
    };
    assert_eq!(
        find_text("", &scoped_id("title", "screens/home.akd")),
        Some("Screen Own Title")
    );
    assert_eq!(
        find_text("card-inst/", &scoped_id("title", "components/card.akd")),
        Some("Overridden Card Title")
    );
    assert_eq!(
        find_text(
            "card-inst/cta/",
            &scoped_id("title", "components/button.akd")
        ),
        Some("Overridden Button Title")
    );
    assert_eq!(
        find_text(
            "card-inst/swap-cta/",
            &scoped_id("title", "components/alt-button.akd")
        ),
        Some("Overridden Swapped Title")
    );
    assert_eq!(
        find_text("card-inst/", &scoped_id("body-item", "screens/home.akd")),
        Some("Custom Slot Fill")
    );
}

#[test]
fn adding_third_colliding_or_renaming_unrelated_file_preserves_existing_ids() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    build_home_settings_card_project(&fs);

    let linked_before = link_project(
        load_project_graph(&fs, &JsonMockParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("load before"),
    )
    .expect("link before");
    let before_ids: Vec<NodeId> = linked_before.document.nodes.keys().cloned().collect();

    write_module(
        &fs,
        "screens/aaa-unrelated.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![make_artboard("about-page", "About")],
            vec![],
        ),
    );
    let mut profile = make_artboard("header", "ProfileHeader");
    profile.children = vec![NodeId::new("title")];
    write_module(
        &fs,
        "screens/auth/v2/profile.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![profile, text_node("title", Some("header"), "Profile")],
            vec![],
        ),
    );

    let linked_after = link_project(
        load_project_graph(&fs, &JsonMockParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("load after"),
    )
    .expect("link after");

    for id in &before_ids {
        assert!(
            linked_after.document.nodes.contains_key(id),
            "existing id `{id}` changed"
        );
    }
    assert!(
        linked_after
            .document
            .nodes
            .contains_key(&scoped_id("header", "screens/auth/v2/profile.akd"))
    );
    assert!(
        linked_after
            .document
            .nodes
            .contains_key(&NodeId::new("about-page"))
    );
}

#[test]
fn duplicate_id_in_single_file_is_still_refused_by_parser() {
    let source = r#"
artboard "Home" id="home" w=390 h=844 {
    frame "A" id="dup" w=100 h=40
    frame "B" id="dup" w=100 h=40
}
"#;
    let err = AkDesignParser
        .parse(source, ParseMode::Strict)
        .expect_err("duplicate id in one file must fail")
        .to_string();
    assert!(err.contains("duplicate node id `dup`"), "got: {err}");
}

#[test]
fn cross_file_link_pattern_manifest_and_find_node_work_end_to_end() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    write_manifest(
        &fs,
        "[page_root_order]\n\"pages/main.akd\" = [\"screens/settings.akd#header\", \"screens/home.akd#header\"]\n",
    );

    let mut home = make_artboard("header", "Home");
    home.children = vec![NodeId::new("cta"), NodeId::new("tile")];
    let mut cta = text_node("cta", Some("header"), "To Settings");
    cta.text = Some(TextData {
        content: "To Settings".to_owned(),
        default_style: TextStyle {
            link: Some(TextLink {
                target: LinkTarget::Node(NodeId::new(node_address(
                    "screens/settings.akd",
                    "header",
                ))),
                new_tab: false,
            }),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    cta.fills = vec![Paint {
        kind: PaintKind::Pattern {
            raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "sourceNodeId".to_owned(),
                PropertyValue::String("tile".to_owned()),
            )]))),
        },
        ..Paint::default()
    }];
    let mut tile = make_node("tile", NodeKind::Rectangle, "Tile");
    tile.parent = Some(NodeId::new("header"));
    write_module(
        &fs,
        "screens/home.akd",
        &mod_with(ModuleKind::Screen, vec![home, cta, tile], vec![]),
    );

    let mut settings = make_artboard("header", "Settings");
    settings.children = vec![NodeId::new("tile")];
    let mut settings_tile = make_node("tile", NodeKind::Rectangle, "SettingsTile");
    settings_tile.parent = Some(NodeId::new("header"));
    write_module(
        &fs,
        "screens/settings.akd",
        &mod_with(ModuleKind::Screen, vec![settings, settings_tile], vec![]),
    );

    let mut page = mod_with(
        ModuleKind::Page,
        vec![],
        vec![
            ("screens/home.akd", "home"),
            ("screens/settings.akd", "settings"),
        ],
    );
    page.document.pages.push(PageMeta {
        id: NodeId::new("page.main"),
        name: "Main".to_owned(),
        ..PageMeta::default()
    });
    write_module(&fs, "pages/main.akd", &page);

    let linked = link_project(
        load_project_graph(&fs, &JsonMockParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("load project"),
    )
    .expect("link project");
    validate_tree(&linked.document).expect("tree valid");

    let home_id = scoped_id("header", "screens/home.akd");
    let settings_id = scoped_id("header", "screens/settings.akd");
    assert_eq!(
        linked.document.pages[0].root_children,
        vec![settings_id.clone(), home_id.clone()]
    );

    let cta_node = &linked.document.nodes[&NodeId::new("cta")];
    assert_eq!(cta_node.link_nodes().next(), Some(&settings_id));
    let PaintKind::Pattern { raw } = &cta_node.fills[0].kind else {
        panic!("expected pattern fill");
    };
    let source = raw
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("sourceNodeId"))
        .and_then(PropertyValue::as_str);
    assert_eq!(source, Some(scoped_id("tile", "screens/home.akd").as_str()));

    assert_eq!(
        linked.document.find_node("cta"),
        FoundNode::One(NodeId::new("cta"))
    );
    assert_eq!(
        linked.document.find_node("header"),
        FoundNode::Many(vec![
            "screens/home.akd#header".to_owned(),
            "screens/settings.akd#header".to_owned(),
        ])
    );
    assert_eq!(
        linked.document.find_node(home_id.as_str()),
        FoundNode::One(home_id.clone())
    );
    assert_eq!(
        linked.document.find_node("screens/home.akd#header"),
        FoundNode::One(home_id)
    );
    assert_eq!(
        linked.document.find_node("screens/home.akd#cta"),
        FoundNode::One(NodeId::new("cta"))
    );
    assert_eq!(
        linked.document.find_node("page.main"),
        FoundNode::One(NodeId::new("page.main"))
    );
    assert_eq!(linked.document.find_node("does-not-exist"), FoundNode::None);
}

#[test]
fn exceptions_fig_wire_id_and_preservation_sidecar_enforced_during_link() {
    let dir_wire = TempDir::new().expect("temp dir");
    let fs_wire = JailedFs::new(dir_wire.path()).expect("jailed fs");
    write_manifest(&fs_wire, "");
    write_module(
        &fs_wire,
        "screens/a.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![make_artboard("12:34", "A")],
            vec![],
        ),
    );
    write_module(
        &fs_wire,
        "screens/b.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![make_artboard("12:34", "B")],
            vec![],
        ),
    );
    let wire_err = link_project(
        load_project_graph(
            &fs_wire,
            &JsonMockParser,
            MANIFEST_FILE,
            ParseMode::LosslessImport,
        )
        .expect("load wire project"),
    )
    .expect_err("12:34 collision must fail link")
    .to_string();
    assert!(wire_err.contains("12:34"), "got: {wire_err}");
    assert!(wire_err.contains("screens/a.akd"), "got: {wire_err}");
    assert!(wire_err.contains("screens/b.akd"), "got: {wire_err}");

    let dir_sidecar = TempDir::new().expect("temp dir");
    let fs_sidecar = JailedFs::new(dir_sidecar.path()).expect("jailed fs");
    write_manifest(&fs_sidecar, "");
    let preserved = PreservedFigData {
        container_version: 21,
        baseline_node_digests: BTreeMap::from([(NodeId::new("header"), "abc".to_owned())]),
        ..PreservedFigData::default()
    };
    fs_sidecar
        .write_atomic(
            PRESERVATION_SIDECAR_PATH,
            &serde_json::to_vec(&preserved).expect("serialize sidecar"),
        )
        .expect("write sidecar");

    let mut home = mod_with(
        ModuleKind::Screen,
        vec![make_artboard("header", "Home")],
        vec![],
    );
    home.preservation_ref = Some(PRESERVATION_SIDECAR_PATH.to_owned());
    write_module(&fs_sidecar, "screens/home.akd", &home);
    write_module(
        &fs_sidecar,
        "screens/settings.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![make_artboard("header", "Settings")],
            vec![],
        ),
    );

    let linked = link_project(
        load_project_graph(
            &fs_sidecar,
            &JsonMockParser,
            MANIFEST_FILE,
            ParseMode::Strict,
        )
        .expect("load sidecar project"),
    )
    .expect("single preserved owner links cleanly");
    validate_tree(&linked.document).expect("sidecar tree valid");
    assert!(linked.document.nodes.contains_key(&NodeId::new("header")));
    assert!(
        linked
            .document
            .nodes
            .contains_key(&scoped_id("header", "screens/settings.akd"))
    );
    assert_eq!(
        linked.document.find_node("header"),
        FoundNode::Many(vec![
            "screens/home.akd#header".to_owned(),
            "screens/settings.akd#header".to_owned(),
        ])
    );
    assert_eq!(
        linked.document.find_node("screens/home.akd#header"),
        FoundNode::One(NodeId::new("header"))
    );
    assert_eq!(
        linked.document.find_node("screens/settings.akd#header"),
        FoundNode::One(scoped_id("header", "screens/settings.akd"))
    );
}

#[test]
fn ambiguous_bare_id_in_manifest_page_root_order_errors_with_addresses() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    write_manifest(
        &fs,
        "[page_root_order]\n\"pages/main.akd\" = [\"header\"]\n",
    );
    write_module(
        &fs,
        "screens/home.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![make_artboard("header", "Home")],
            vec![],
        ),
    );
    write_module(
        &fs,
        "screens/settings.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![make_artboard("header", "Settings")],
            vec![],
        ),
    );
    let mut page = mod_with(
        ModuleKind::Page,
        vec![],
        vec![
            ("screens/home.akd", "home"),
            ("screens/settings.akd", "settings"),
        ],
    );
    page.document.pages.push(PageMeta {
        id: NodeId::new("page.main"),
        name: "Main".to_owned(),
        ..PageMeta::default()
    });
    write_module(&fs, "pages/main.akd", &page);

    let err = link_project(
        load_project_graph(&fs, &JsonMockParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("load project"),
    )
    .expect_err("ambiguous manifest page_root_order must fail")
    .to_string();
    assert!(err.contains("screens/home.akd#header"), "got: {err}");
    assert!(err.contains("screens/settings.akd#header"), "got: {err}");
}

#[test]
fn non_colliding_project_produces_identical_bare_ids() {
    let dir = TempDir::new().expect("temp dir");
    let fs = setup_valid_split_project(&dir);
    let linked = link_project(
        load_project_graph(
            &fs,
            &JsonMockParser,
            "screens/home.akdesign",
            ParseMode::Strict,
        )
        .expect("load project"),
    )
    .expect("link project");
    assert!(
        linked
            .document
            .nodes
            .keys()
            .all(|id| !id.as_str().contains('@')),
        "non-colliding project must not scope any node id"
    );
    assert!(
        linked
            .source_index
            .node_to_file
            .keys()
            .all(|id| !id.as_str().contains('@')),
        "non-colliding source_index must stay bare"
    );
}

#[test]
fn real_akd_syntax_project_with_colliding_ids_links_and_expands() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    write_manifest(&fs, "");

    fs.write_atomic(
        "components/card.akd",
        br#"
component "Card" id="header" w=200 h=80 {
    text "Card Default" id="title"
}
"#,
    )
    .expect("write card");
    fs.write_atomic(
        "screens/home.akd",
        br#"
use "components/card.akd" as card

artboard "Home" id="header" w=390 h=844 {
    text "Home Title" id="title" link-to="screens/settings.akd#header"
    instance "Hero" id="hero" component="card.header" {
        override "title" text="Home Card"
    }
}
"#,
    )
    .expect("write home");
    fs.write_atomic(
        "screens/settings.akd",
        br#"
use "components/card.akd" as card

artboard "Settings" id="header" w=390 h=844 {
    text "Settings Title" id="title"
    instance "Hero" id="hero" component="card::header" {
        override "title" text="Settings Card"
    }
}
"#,
    )
    .expect("write settings");

    let linked = link_project(
        load_project_graph(&fs, &AkDesignParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("parse and load real akd project"),
    )
    .expect("link real akd project");
    validate_tree(&linked.document).expect("tree valid");

    let home_title_id = scoped_id("title", "screens/home.akd");
    let settings_header_id = scoped_id("header", "screens/settings.akd");
    assert_eq!(
        linked.document.nodes[&home_title_id].link_nodes().next(),
        Some(&settings_header_id)
    );

    let expanded =
        expand_scene(&linked.document, &linked.document.pages[0].id).expect("expand scene");
    let card_title_id = scoped_id("title", "components/card.akd");
    let home_hero_id = scoped_id("hero", "screens/home.akd");
    let settings_hero_id = scoped_id("hero", "screens/settings.akd");
    let text_of = |substr: &str, suffix: &NodeId| {
        expanded
            .iter()
            .find(|(occ, _)| {
                occ.as_str().contains(substr) && occ.as_str().ends_with(suffix.as_str())
            })
            .and_then(|(_, inst)| inst.effective_node.text.as_ref())
            .map(|t| t.content.as_str())
    };
    assert_eq!(
        text_of(home_hero_id.as_str(), &card_title_id),
        Some("Home Card")
    );
    assert_eq!(
        text_of(settings_hero_id.as_str(), &card_title_id),
        Some("Settings Card")
    );
}

#[test]
fn component_root_and_variant_sibling_overrides_expand_with_scoped_ids() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    write_manifest(&fs, "");

    let mut btn_set = make_node("btn-set", NodeKind::ComponentSet, "Button");
    btn_set.children = vec![NodeId::new("var-default"), NodeId::new("var-hover")];
    let mut var_default = make_node("var-default", NodeKind::Component, "State=Default");
    var_default.parent = Some(NodeId::new("btn-set"));
    var_default.children = vec![NodeId::new("label")];
    let label_default = text_node("label", Some("var-default"), "Default");
    let mut var_hover = make_node("var-hover", NodeKind::Component, "State=Hover");
    var_hover.parent = Some(NodeId::new("btn-set"));
    var_hover.children = vec![NodeId::new("title")];
    let label_hover = text_node("title", Some("var-hover"), "Hover Default");
    write_module(
        &fs,
        "components/button.akd",
        &mod_with(
            ModuleKind::Component,
            vec![btn_set, var_default, label_default, var_hover, label_hover],
            vec![],
        ),
    );

    let mut card = make_node("header", NodeKind::Component, "Card");
    card.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: akort_design::ir::ColorRgba::from_hex("#ff0000").expect("red"),
            token_ref: None,
        },
        ..Paint::default()
    }];
    card.children = vec![NodeId::new("title")];
    write_module(
        &fs,
        "components/card.akd",
        &mod_with(
            ModuleKind::Component,
            vec![card, text_node("title", Some("header"), "Card")],
            vec![],
        ),
    );

    let mut home = make_artboard("header", "Home");
    home.children = vec![
        NodeId::new("title"),
        NodeId::new("btn-set-inst"),
        NodeId::new("btn-var-inst"),
        NodeId::new("card-inst"),
    ];
    let mut btn_set_inst = make_node("btn-set-inst", NodeKind::Instance, "BtnSetInst");
    btn_set_inst.parent = Some(NodeId::new("header"));
    btn_set_inst.component_id = Some(NodeId::new("btn.btn-set"));
    btn_set_inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "State".to_owned(),
            value: OverrideValue::Property(PropertyValue::String("Hover".to_owned())),
        },
        InstanceOverride {
            target_path: "title".to_owned(),
            value: OverrideValue::Text("Hovered CTA".to_owned()),
        },
    ];
    let mut btn_var_inst = make_node("btn-var-inst", NodeKind::Instance, "BtnVarInst");
    btn_var_inst.parent = Some(NodeId::new("header"));
    btn_var_inst.component_id = Some(NodeId::new("btn.var-default"));
    btn_var_inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "State".to_owned(),
            value: OverrideValue::Property(PropertyValue::String("Hover".to_owned())),
        },
        InstanceOverride {
            target_path: "title".to_owned(),
            value: OverrideValue::Text("Sibling Variant Target".to_owned()),
        },
    ];
    let mut card_inst = make_node("card-inst", NodeKind::Instance, "CardInst");
    card_inst.parent = Some(NodeId::new("header"));
    card_inst.component_id = Some(NodeId::new("card.header"));
    card_inst.instance_overrides = vec![InstanceOverride {
        target_path: "header".to_owned(),
        value: OverrideValue::Fills(Vec::new()),
    }];
    write_module(
        &fs,
        "screens/home.akd",
        &mod_with(
            ModuleKind::Screen,
            vec![
                home,
                text_node("title", Some("header"), "Home"),
                btn_set_inst,
                btn_var_inst,
                card_inst,
            ],
            vec![
                ("components/button.akd", "btn"),
                ("components/card.akd", "card"),
            ],
        ),
    );

    let linked = link_project(
        load_project_graph(&fs, &JsonMockParser, MANIFEST_FILE, ParseMode::Strict).expect("load"),
    )
    .expect("link");
    validate_tree(&linked.document).expect("tree valid");
    assert_eq!(
        linked.document.nodes[&NodeId::new("btn-var-inst")].instance_overrides[1].target_path,
        scoped_id("title", "components/button.akd").as_str()
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("card-inst")].instance_overrides[0].target_path,
        scoped_id("header", "components/card.akd").as_str()
    );
    let expanded =
        expand_scene(&linked.document, &linked.document.pages[0].id).expect("expand scene");

    let hover_title = expanded
        .iter()
        .find(|(occ, _)| {
            occ.as_str().contains("btn-set-inst/")
                && occ
                    .as_str()
                    .ends_with(scoped_id("title", "components/button.akd").as_str())
        })
        .and_then(|(_, inst)| inst.effective_node.text.as_ref())
        .map(|t| t.content.as_str());
    assert_eq!(hover_title, Some("Hovered CTA"));

    let card_root_fills = expanded
        .iter()
        .find(|(occ, _)| occ.as_str().ends_with("card-inst"))
        .map(|(_, inst)| inst.effective_node.fills.len());
    assert_eq!(card_root_fills, Some(0));
}
