use std::collections::{BTreeMap, BTreeSet};

use akort_design::fs::JailedFs;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, ColorRgba, DocumentColorProfile, ModuleKind,
    NodeId, NodeKind, PageMeta, Paint, PaintKind, ParseMode, PreservedFigData, ProjectManifest,
    SharedStyle, SharedStyleKind, TextData, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue, WireGuid,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph, parse_manifest_toml};
use akort_design::split_io::{compute_baseline_digests, split_import, validate_merged_modules};
use tempfile::TempDir;

use crate::common::{MockFormatter, build_rich_document, make_node, plan_to_split_project};

#[test]
fn split_import_losslessly_partitions_multi_page_document() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();

    let plan = split_import(&doc, &assets, &formatter).expect("split import");
    assert!(plan.deletes.is_empty());

    let paths: Vec<&str> = plan.writes.iter().map(|w| w.rel_path.as_str()).collect();
    let mut sorted_paths = paths.clone();
    sorted_paths.sort_unstable();
    assert_eq!(paths, sorted_paths);

    let (project, _digests) = plan_to_split_project(&plan, assets);
    assert_eq!(project.manifest.name, "Acme Design");
    assert_eq!(
        project.manifest.color_profile,
        Some(DocumentColorProfile::Srgb)
    );
    assert_eq!(
        project.manifest.pages,
        vec![
            "pages/app.akdesign".to_owned(),
            "pages/library.akdesign".to_owned(),
        ]
    );
    assert!(project.manifest.rules.strict_ids);

    let tokens_mod = project
        .modules
        .get("tokens/tokens.akdesign")
        .expect("tokens module");
    assert_eq!(tokens_mod.kind, ModuleKind::Token);
    assert!(tokens_mod.document.collections.contains_key("colors"));
    assert!(tokens_mod.document.styles.contains_key("surface.card"));

    let btn_mod = project
        .modules
        .get("components/primary-button.akdesign")
        .expect("button component");
    assert_eq!(btn_mod.kind, ModuleKind::Component);
    assert!(
        btn_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/tokens.akdesign")
    );
    assert!(matches!(
        &btn_mod.document.nodes[&NodeId::new("comp.btn")].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "tokens.colors.brand.primary"
    ));

    let card_mod = project
        .modules
        .get("components/card-shell.akdesign")
        .expect("card component");
    assert!(
        card_mod
            .uses
            .iter()
            .any(|u| u.module_path == "components/primary-button.akdesign")
    );
    assert_eq!(
        card_mod.document.nodes[&NodeId::new("comp.card.cta")].component_id,
        Some(NodeId::new("primary-button.comp.btn"))
    );

    let home_mod = project
        .modules
        .get("screens/home.akdesign")
        .expect("home screen");
    assert_eq!(home_mod.kind, ModuleKind::Screen);
    assert_eq!(
        home_mod
            .document
            .nodes
            .values()
            .filter(|n| n.is_artboard)
            .count(),
        1
    );
    assert!(
        home_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/tokens.akdesign")
    );
    assert!(
        home_mod
            .uses
            .iter()
            .any(|u| u.module_path == "components/primary-button.akdesign")
    );
    assert!(home_mod.document.code_connect.contains_key("screen.home"));
    assert_eq!(
        home_mod.document.nodes[&NodeId::new("screen.home")].wire_guid,
        Some(WireGuid::new(3, 1))
    );

    let settings_mod = project
        .modules
        .get("screens/settings.akdesign")
        .expect("settings screen");
    assert_eq!(settings_mod.kind, ModuleKind::Screen);
    assert_eq!(
        settings_mod
            .document
            .nodes
            .values()
            .filter(|n| n.is_artboard)
            .count(),
        1
    );

    let app_page = project.modules.get("pages/app.akdesign").expect("app page");
    assert_eq!(app_page.kind, ModuleKind::Page);
    assert_eq!(app_page.document.pages.len(), 1);
    assert_eq!(
        app_page.document.pages[0].root_children,
        vec![
            NodeId::new("sec.flows"),
            NodeId::new("screen.home"),
            NodeId::new("note.scratch"),
            NodeId::new("screen.settings"),
        ]
    );
    assert!(
        app_page
            .document
            .nodes
            .contains_key(&NodeId::new("sec.flows"))
    );
    assert!(
        app_page
            .document
            .nodes
            .contains_key(&NodeId::new("note.scratch"))
    );
    assert!(
        app_page
            .uses
            .iter()
            .any(|u| u.module_path == "screens/home.akdesign")
    );
    assert!(
        app_page
            .uses
            .iter()
            .any(|u| u.module_path == "screens/settings.akdesign")
    );

    let mut merged_ids = BTreeSet::new();
    for module in project.modules.values() {
        for id in module.document.nodes.keys() {
            assert!(merged_ids.insert(id.clone()), "duplicate node {id}");
        }
    }
    assert_eq!(merged_ids.len(), doc.nodes.len());
    validate_merged_modules(&project.modules).expect("merged split project valid");

    let sidecar_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "preservation/fig-envelope.json")
        .expect("preservation sidecar");
    let sidecar: PreservedFigData =
        serde_json::from_slice(&sidecar_write.contents).expect("parse sidecar");
    assert_eq!(sidecar.baseline_node_digests.len(), doc.nodes.len());
    assert_eq!(sidecar.baseline_collection_digests.len(), 1);
    assert_eq!(sidecar.baseline_variable_digests.len(), 1);
    assert_eq!(sidecar.baseline_style_digests.len(), 1);

    let asset_path = format!("assets/{}.png", "cd".repeat(32));
    assert!(plan.writes.iter().any(|w| w.rel_path == asset_path));
}

#[test]
fn split_import_display_p3_pages_section_artboard_assets_and_roundtrip_digests() {
    let mut doc = AkDesignDocument {
        name: "DisplayP3 App".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::DisplayP3,
        ..Default::default()
    };

    let brand_blue = ColorRgba::from_hex("#1a66e6").expect("valid hex");
    let surface_white = ColorRgba::from_hex("#ffffff").expect("valid hex");

    doc.collections.insert(
        "colors".to_owned(),
        VariableCollection {
            name: "colors".to_owned(),
            default_mode: "Light".to_owned(),
            modes: vec![VariableMode {
                id: "1:0".to_owned(),
                name: "Light".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "brand.primary".to_owned(),
                    VariableDef {
                        name: "brand.primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Light".to_owned(),
                            VariableValue::Color(brand_blue),
                        )]),
                        description: Some("Primary brand blue".to_owned()),
                        semantic: None,
                        usage: None,
                    },
                ),
                (
                    "brand.cta".to_owned(),
                    VariableDef {
                        name: "brand.cta".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Light".to_owned(),
                            VariableValue::Alias {
                                collection: String::new(),
                                name: "colors.brand.primary".to_owned(),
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
    doc.styles.insert(
        "surface.card".to_owned(),
        SharedStyle {
            name: "surface.card".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: surface_white,
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );

    let mut comp_btn = make_node("comp.btn", "comp.btn", NodeKind::Component, "PrimaryButton");
    comp_btn.parent = Some(NodeId::new("page.library"));
    comp_btn.wire_guid = Some(WireGuid::new(1, 10));
    comp_btn.order_key = "a0".to_owned();
    comp_btn.width = 120.0;
    comp_btn.height = 40.0;
    comp_btn.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: None,
        },
        ..Paint::default()
    }];
    comp_btn.children = vec![NodeId::new("comp.btn.label")];

    let mut comp_btn_label = make_node("comp.btn.label", "comp.btn.label", NodeKind::Text, "Label");
    comp_btn_label.parent = Some(NodeId::new("comp.btn"));
    comp_btn_label.wire_guid = Some(WireGuid::new(1, 11));
    comp_btn_label.order_key = "a0".to_owned();
    comp_btn_label.text = Some(TextData {
        content: "Click".to_owned(),
        ..TextData::default()
    });

    let mut sec_flows = make_node("sec.flows", "sec.flows", NodeKind::Section, "Flows");
    sec_flows.parent = Some(NodeId::new("page.app"));
    sec_flows.wire_guid = Some(WireGuid::new(2, 1));
    sec_flows.order_key = "a0".to_owned();
    sec_flows.children = vec![NodeId::new("sec.flows.card")];

    let mut nested_artboard = make_node(
        "sec.flows.card",
        "sec.flows.card",
        NodeKind::Frame,
        "NestedCard",
    );
    nested_artboard.parent = Some(NodeId::new("sec.flows"));
    nested_artboard.is_artboard = true;
    nested_artboard.wire_guid = Some(WireGuid::new(2, 2));
    nested_artboard.order_key = "a0".to_owned();
    nested_artboard.width = 320.0;
    nested_artboard.height = 200.0;

    let mut screen_home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    screen_home.parent = Some(NodeId::new("page.app"));
    screen_home.is_artboard = true;
    screen_home.wire_guid = Some(WireGuid::new(3, 1));
    screen_home.order_key = "a1".to_owned();
    screen_home.width = 1440.0;
    screen_home.height = 900.0;
    screen_home.children = vec![NodeId::new("screen.home.btn")];

    let mut home_btn = make_node(
        "screen.home.btn",
        "screen.home.btn",
        NodeKind::Instance,
        "HeroButton",
    );
    home_btn.parent = Some(NodeId::new("screen.home"));
    home_btn.wire_guid = Some(WireGuid::new(3, 2));
    home_btn.order_key = "a0".to_owned();
    home_btn.component_id = Some(NodeId::new("comp.btn"));

    for node in [
        comp_btn,
        comp_btn_label,
        sec_flows,
        nested_artboard,
        screen_home,
        home_btn,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    doc.pages = vec![
        PageMeta {
            id: NodeId::new("page.app"),
            name: "App".to_owned(),
            background: None,
            root_children: vec![NodeId::new("sec.flows"), NodeId::new("screen.home")],
        },
        PageMeta {
            id: NodeId::new("page.library"),
            name: "Library".to_owned(),
            background: None,
            root_children: vec![NodeId::new("comp.btn")],
        },
    ];

    let canonical_asset_sha = "ef".repeat(32);
    let mut preserved = PreservedFigData {
        container_version: 21,
        color_profile: DocumentColorProfile::Srgb,
        ..PreservedFigData::default()
    };
    preserved
        .asset_wire_to_sha256
        .insert("wire_img_42".to_owned(), canonical_asset_sha.clone());
    doc.preserved = Some(preserved.into());

    let mut assets = AssetStore::new();
    assets.insert(
        "wire_img_42",
        vec![0x89, 0x50, 0x4E, 0x47],
        AssetSnapshot {
            sha256: "wire_img_42".to_owned(),
            ext: "png".to_owned(),
            width: Some(1),
            height: Some(1),
            byte_len: 4,
        },
    );

    let plan = split_import(&doc, &assets, &AkDesignFormatter::new()).expect("split import");

    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    // Section-nested artboard must stay inside pages/app.akdesign, not extracted under screens/.
    assert!(!by_path.contains_key("screens/nested-card.akdesign"));
    assert!(by_path.contains_key("screens/home.akdesign"));
    assert!(by_path.contains_key("components/primary-button.akdesign"));
    assert!(by_path.contains_key("pages/app.akdesign"));
    assert!(by_path.contains_key("pages/library.akdesign"));

    // Canonical 64-hex asset path resolved via preserved.asset_wire_to_sha256.
    let expected_asset_path = format!("assets/{canonical_asset_sha}.png");
    assert!(by_path.contains_key(expected_asset_path.as_str()));

    let manifest: ProjectManifest =
        toml::from_str(std::str::from_utf8(by_path["akdesign.toml"]).expect("utf8 manifest"))
            .expect("parse manifest");
    assert_eq!(
        manifest.color_profile,
        Some(DocumentColorProfile::DisplayP3)
    );
    assert_eq!(
        manifest.pages,
        vec![
            "pages/app.akdesign".to_owned(),
            "pages/library.akdesign".to_owned(),
        ]
    );

    let home_src = std::str::from_utf8(by_path["screens/home.akdesign"]).expect("utf8 home");
    assert!(home_src.contains("component=\"primary-button.comp.btn\""));

    let sidecar: PreservedFigData =
        serde_json::from_slice(by_path["preservation/fig-envelope.json"]).expect("parse sidecar");
    assert_eq!(sidecar.color_profile, DocumentColorProfile::DisplayP3);
    assert_eq!(sidecar.baseline_node_digests.len(), doc.nodes.len());

    // Cold reload through real AkDesignParser + JailedFs + load_project_graph + link_project.
    let temp = TempDir::new().expect("tempdir");
    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write file");
    }
    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load project graph");
    let linked = link_project(graph).expect("link project");

    assert_eq!(
        linked.document.color_profile,
        DocumentColorProfile::DisplayP3
    );
    assert_eq!(
        linked
            .document
            .pages
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        vec!["page.app", "page.library"]
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.home")].parent,
        None
    );
    assert_eq!(linked.document.nodes[&NodeId::new("comp.btn")].parent, None);
    assert_eq!(
        linked.document.nodes[&NodeId::new("sec.flows.card")].parent,
        Some(NodeId::new("sec.flows"))
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.home.btn")].component_id,
        Some(NodeId::new("comp.btn"))
    );

    let reloaded_preserved = linked
        .document
        .preserved
        .as_deref()
        .expect("reloaded sidecar");
    let linked_digests = compute_baseline_digests(&linked.document);
    assert_eq!(
        linked_digests.nodes,
        reloaded_preserved.baseline_node_digests
    );
    assert_eq!(
        linked_digests.collections,
        reloaded_preserved.baseline_collection_digests
    );
    assert_eq!(
        linked_digests.variables,
        reloaded_preserved.baseline_variable_digests
    );
    assert_eq!(
        linked_digests.styles,
        reloaded_preserved.baseline_style_digests
    );
}

#[test]
fn f32_split_import_persists_exact_page_root_order() {
    let mut doc = AkDesignDocument {
        name: "Page Root Order".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut screen_a = make_node("screen.a", "screen.a", NodeKind::Frame, "ScreenA");
    screen_a.is_artboard = true;
    screen_a.width = 1440.0;
    screen_a.height = 900.0;

    let mut note_mid = make_node("note.mid", "note.mid", NodeKind::Text, "MidNote");
    note_mid.text = Some(TextData {
        content: "Between screens".to_owned(),
        ..TextData::default()
    });

    let mut screen_b = make_node("screen.b", "screen.b", NodeKind::Frame, "ScreenB");
    screen_b.is_artboard = true;
    screen_b.width = 1440.0;
    screen_b.height = 900.0;

    for node in [screen_a, note_mid, screen_b] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![
            NodeId::new("screen.a"),
            NodeId::new("note.mid"),
            NodeId::new("screen.b"),
        ],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");

    let manifest_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("akdesign.toml");
    let parsed_manifest =
        parse_manifest_toml(std::str::from_utf8(&manifest_write.contents).expect("manifest utf8"))
            .expect("parse manifest");
    assert_eq!(
        parsed_manifest
            .manifest
            .page_root_order
            .get("pages/app.akdesign"),
        Some(&vec![
            "screen.a".to_owned(),
            "note.mid".to_owned(),
            "screen.b".to_owned(),
        ])
    );

    let temp = TempDir::new().expect("tempdir");
    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write");
    }

    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load project graph");
    let linked = link_project(graph).expect("link project");

    assert_eq!(
        linked.document.pages[0].root_children,
        vec![
            NodeId::new("screen.a"),
            NodeId::new("note.mid"),
            NodeId::new("screen.b"),
        ]
    );
}
