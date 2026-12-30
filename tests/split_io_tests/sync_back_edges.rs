use std::collections::BTreeMap;

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, DocumentColorProfile, ModuleKind, NodeId, NodeKind,
    PageMeta, Paint, PaintKind, ParseMode, ParsedModule, ProjectManifest, SplitProject, TextData,
    UseDecl, VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::split_io::sync_back;
use akort_design::traits::DesignFormatter;
use tempfile::TempDir;

use crate::common::{MockFormatter, make_digest, make_node};

#[test]
fn sync_back_real_formatter_cross_screen_reparent_multi_token_and_page_move() {
    let brand_blue = ColorRgba::from_hex("#1a66e6").expect("hex");
    let formatter = AkDesignFormatter::new();

    let mut modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    modules.insert(
        "tokens/brand.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Token,
            rel_path: "tokens/brand.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                collections: BTreeMap::from([(
                    "brand".to_owned(),
                    VariableCollection {
                        name: "brand".to_owned(),
                        default_mode: "Light".to_owned(),
                        modes: vec![VariableMode {
                            id: "Light".to_owned(),
                            name: "Light".to_owned(),
                        }],
                        variables: BTreeMap::from([(
                            "primary".to_owned(),
                            VariableDef {
                                name: "primary".to_owned(),
                                var_type: VariableType::Color,
                                values_by_mode: BTreeMap::from([(
                                    "Light".to_owned(),
                                    VariableValue::Color(brand_blue),
                                )]),
                                description: None,
                                semantic: None,
                                usage: None,
                            },
                        )]),
                    },
                )]),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "tokens/brand-light.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Token,
            rel_path: "tokens/brand-light.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                collections: BTreeMap::from([(
                    "brand.light".to_owned(),
                    VariableCollection {
                        name: "brand.light".to_owned(),
                        default_mode: "Light".to_owned(),
                        modes: vec![VariableMode {
                            id: "Light".to_owned(),
                            name: "Light".to_owned(),
                        }],
                        variables: BTreeMap::from([(
                            "primary".to_owned(),
                            VariableDef {
                                name: "primary".to_owned(),
                                var_type: VariableType::Color,
                                values_by_mode: BTreeMap::from([(
                                    "Light".to_owned(),
                                    VariableValue::Color(brand_blue),
                                )]),
                                description: None,
                                semantic: None,
                                usage: None,
                            },
                        )]),
                    },
                )]),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "tokens/spacing.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Token,
            rel_path: "tokens/spacing.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                collections: BTreeMap::from([(
                    "spacing".to_owned(),
                    VariableCollection {
                        name: "spacing".to_owned(),
                        default_mode: "Default".to_owned(),
                        modes: vec![VariableMode {
                            id: "Default".to_owned(),
                            name: "Default".to_owned(),
                        }],
                        variables: BTreeMap::from([(
                            "md".to_owned(),
                            VariableDef {
                                name: "md".to_owned(),
                                var_type: VariableType::Float,
                                values_by_mode: BTreeMap::from([(
                                    "Default".to_owned(),
                                    VariableValue::Float(16.0),
                                )]),
                                description: None,
                                semantic: None,
                                usage: None,
                            },
                        )]),
                    },
                )]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    home.is_artboard = true;
    home.width = 1440.0;
    home.height = 900.0;
    home.children = vec![
        NodeId::new("screen.home.card"),
        NodeId::new("screen.home.dotted"),
    ];

    let mut home_card = make_node(
        "screen.home.card",
        "screen.home.card",
        NodeKind::Frame,
        "BrandCard",
    );
    home_card.parent = Some(NodeId::new("screen.home"));
    home_card.width = 200.0;
    home_card.height = 100.0;
    home_card.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: Some("brand.brand.primary".to_owned()),
        },
        ..Paint::default()
    }];

    let mut home_dotted = make_node(
        "screen.home.dotted",
        "screen.home.dotted",
        NodeKind::Frame,
        "DottedCard",
    );
    home_dotted.parent = Some(NodeId::new("screen.home"));
    home_dotted.width = 180.0;
    home_dotted.height = 80.0;
    home_dotted.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: Some("brand-light.brand.light.primary".to_owned()),
        },
        ..Paint::default()
    }];

    modules.insert(
        "screens/home.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: "screens/home.akdesign".to_owned(),
            uses: vec![
                UseDecl {
                    module_path: "tokens/brand.akdesign".to_owned(),
                    alias: "brand".to_owned(),
                    span: None,
                },
                UseDecl {
                    module_path: "tokens/brand-light.akdesign".to_owned(),
                    alias: "brand-light".to_owned(),
                    span: None,
                },
            ],
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                nodes: BTreeMap::from([
                    (home.id.clone(), home),
                    (home_card.id.clone(), home_card),
                    (home_dotted.id.clone(), home_dotted),
                ]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut settings = make_node(
        "screen.settings",
        "screen.settings",
        NodeKind::Frame,
        "Settings",
    );
    settings.is_artboard = true;
    settings.width = 1440.0;
    settings.height = 900.0;
    settings.children = vec![NodeId::new("screen.settings.box")];

    let mut settings_box = make_node(
        "screen.settings.box",
        "screen.settings.box",
        NodeKind::Frame,
        "SpacingBox",
    );
    settings_box.parent = Some(NodeId::new("screen.settings"));
    settings_box.width = 100.0;
    settings_box.height = 100.0;
    settings_box.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("gap".to_owned(), "spacing.spacing.md".to_owned())]),
    };

    modules.insert(
        "screens/settings.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: "screens/settings.akdesign".to_owned(),
            uses: vec![UseDecl {
                module_path: "tokens/spacing.akdesign".to_owned(),
                alias: "spacing".to_owned(),
                span: None,
            }],
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                nodes: BTreeMap::from([
                    (settings.id.clone(), settings),
                    (settings_box.id.clone(), settings_box),
                ]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    modules.insert(
        "pages/app.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/app.akdesign".to_owned(),
            uses: vec![
                UseDecl {
                    module_path: "screens/home.akdesign".to_owned(),
                    alias: "home".to_owned(),
                    span: None,
                },
                UseDecl {
                    module_path: "screens/settings.akdesign".to_owned(),
                    alias: "settings".to_owned(),
                    span: None,
                },
            ],
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.app"),
                    name: "App".to_owned(),
                    background: None,
                    background_token: None,
                    root_children: Vec::new(),
                }],
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut archive_note = make_node(
        "note.archive",
        "note.archive",
        NodeKind::Text,
        "ArchiveNote",
    );
    archive_note.text = Some(TextData {
        content: "Archived screens".to_owned(),
        ..TextData::default()
    });
    modules.insert(
        "pages/archive.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/archive.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.archive"),
                    name: "Archive".to_owned(),
                    background: None,
                    background_token: None,
                    root_children: vec![archive_note.id.clone()],
                }],
                nodes: BTreeMap::from([(archive_note.id.clone(), archive_note)]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    // Use page ID and page name in manifest.pages to verify P2 #1 linker alignment.
    let manifest = ProjectManifest {
        name: "MultiToken".to_owned(),
        color_profile: Some(DocumentColorProfile::Srgb),
        pages: vec!["page.app".to_owned(), "Archive".to_owned()],
        ..Default::default()
    };

    let temp = TempDir::new().expect("tempdir");
    std::fs::write(
        temp.path().join("akdesign.toml"),
        toml::to_string_pretty(&manifest).expect("manifest toml"),
    )
    .expect("write manifest");
    for (rel_path, module) in &modules {
        let formatted = formatter.format_module(module).expect("format module");
        let full = temp.path().join(rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, formatted).expect("write module");
    }

    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let initial_graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load initial graph");
    let initial_linked = link_project(initial_graph.clone()).expect("link initial");

    let split_project = SplitProject {
        manifest: initial_graph.manifest.manifest.clone(),
        modules: initial_graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: initial_graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let mut digests = BTreeMap::new();
    digests.insert(
        "akdesign.toml".to_owned(),
        jailed.stat_digest("akdesign.toml").expect("stat manifest"),
    );
    for rel_path in initial_graph.modules.keys() {
        digests.insert(
            rel_path.clone(),
            jailed.stat_digest(rel_path).expect("stat module"),
        );
    }

    // 1. Reparent screen.home.card (brand.primary) and screen.home.dotted (dotted collection brand.light.primary)
    //    into screen.settings (importing spacing).
    // 2. Move screen.settings from page.app to page.archive.
    let mut edited = initial_linked.document;
    let card_id = NodeId::new("screen.home.card");
    let dotted_id = NodeId::new("screen.home.dotted");
    let settings_id = NodeId::new("screen.settings");
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home"))
        .expect("home")
        .children
        .retain(|c| c != &card_id && c != &dotted_id);
    edited
        .nodes
        .get_mut(&settings_id)
        .expect("settings")
        .children
        .extend([card_id.clone(), dotted_id.clone()]);
    edited.nodes.get_mut(&card_id).expect("card").parent = Some(settings_id.clone());
    edited.nodes.get_mut(&dotted_id).expect("dotted").parent = Some(settings_id.clone());

    edited.pages[0].root_children.retain(|r| r != &settings_id);
    edited.pages[1].root_children.push(settings_id.clone());

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter).expect("sync back");
    for del in &sync_plan.deletes {
        let _ = std::fs::remove_file(temp.path().join(&del.rel_path));
    }
    for write in &sync_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write synced");
    }

    // Verify stale page use was pruned and multi-token imports were resolved per defining module.
    let app_src = std::fs::read_to_string(temp.path().join("pages/app.akdesign")).expect("app");
    assert!(!app_src.contains("screens/settings.akdesign"));
    let archive_src =
        std::fs::read_to_string(temp.path().join("pages/archive.akdesign")).expect("archive");
    assert!(archive_src.contains("screens/settings.akdesign"));

    let settings_src =
        std::fs::read_to_string(temp.path().join("screens/settings.akdesign")).expect("settings");
    assert!(settings_src.contains("tokens/brand.akdesign"));
    assert!(settings_src.contains("tokens/brand-light.akdesign"));
    assert!(settings_src.contains("tokens/spacing.akdesign"));
    assert!(settings_src.contains("$brand.brand.primary"));
    assert!(settings_src.contains("$brand-light.brand.light.primary"));
    assert!(settings_src.contains("$spacing.spacing.md"));

    let updated_manifest: ProjectManifest = toml::from_str(
        &std::fs::read_to_string(temp.path().join("akdesign.toml")).expect("manifest"),
    )
    .expect("parse updated manifest");
    assert_eq!(
        updated_manifest.pages,
        vec![
            "pages/app.akdesign".to_owned(),
            "pages/archive.akdesign".to_owned(),
        ]
    );

    // Cold reload through real AkDesignParser + JailedFs + link_project must succeed cleanly.
    let reloaded_graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("reload graph");
    let reloaded = link_project(reloaded_graph).expect("relink multi-token project");

    assert_eq!(
        reloaded.document.nodes[&card_id].parent,
        Some(settings_id.clone())
    );
    assert!(matches!(
        &reloaded.document.nodes[&card_id].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "brand.primary"
    ));
    assert!(matches!(
        &reloaded.document.nodes[&dotted_id].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "brand.light.primary"
    ));
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("screen.settings.box")]
            .variable_bindings
            .fields
            .get("gap")
            .map(String::as_str),
        Some("spacing.md")
    );
    assert!(
        !reloaded.document.pages[0]
            .root_children
            .contains(&settings_id)
    );
    assert!(
        reloaded.document.pages[1]
            .root_children
            .contains(&settings_id)
    );
}

#[test]
fn sync_back_preserves_live_page_to_page_composition_uses() {
    let formatter = MockFormatter::new();

    let mut screen_a = make_node("screen.a", "screen.a", NodeKind::Frame, "ScreenA");
    screen_a.is_artboard = true;
    let detail_note = make_node("note.detail", "note.detail", NodeKind::Text, "DetailNote");

    let mut modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    modules.insert(
        "screens/screen-a.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: "screens/screen-a.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "PageComp".to_owned(),
                version: 1,
                nodes: BTreeMap::from([(screen_a.id.clone(), screen_a.clone())]),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "pages/index.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/index.akdesign".to_owned(),
            uses: vec![
                UseDecl {
                    module_path: "pages/detail.akdesign".to_owned(),
                    alias: "detail".to_owned(),
                    span: None,
                },
                UseDecl {
                    module_path: "screens/screen-a.akdesign".to_owned(),
                    alias: "screen-a".to_owned(),
                    span: None,
                },
            ],
            document: AkDesignDocument {
                name: "PageComp".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.index"),
                    name: "Index".to_owned(),
                    background: None,
                    background_token: None,
                    root_children: vec![screen_a.id.clone()],
                }],
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "pages/detail.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/detail.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "PageComp".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.detail"),
                    name: "Detail".to_owned(),
                    background: None,
                    background_token: None,
                    root_children: vec![detail_note.id.clone()],
                }],
                nodes: BTreeMap::from([(detail_note.id.clone(), detail_note.clone())]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let project = SplitProject {
        manifest: ProjectManifest {
            name: "PageComp".to_owned(),
            color_profile: Some(DocumentColorProfile::Srgb),
            pages: vec![
                "pages/index.akdesign".to_owned(),
                "pages/detail.akdesign".to_owned(),
            ],
            ..Default::default()
        },
        modules,
        preservation: None,
        assets: AssetStore::new(),
    };
    let digests = BTreeMap::from([
        (
            "screens/screen-a.akdesign".to_owned(),
            make_digest(1, 1_700_000_000_000_000_000),
        ),
        (
            "pages/index.akdesign".to_owned(),
            make_digest(2, 1_700_000_000_000_001_000),
        ),
        (
            "pages/detail.akdesign".to_owned(),
            make_digest(3, 1_700_000_000_000_002_000),
        ),
    ]);

    // Move screen.a from Index to Detail: Index must prune screens/screen-a.akdesign
    // while keeping its live Page -> Page use of pages/detail.akdesign!
    let edited = AkDesignDocument {
        name: "PageComp".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![
            PageMeta {
                id: NodeId::new("page.index"),
                name: "Index".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            },
            PageMeta {
                id: NodeId::new("page.detail"),
                name: "Detail".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![detail_note.id.clone(), screen_a.id.clone()],
            },
        ],
        nodes: BTreeMap::from([
            (screen_a.id.clone(), screen_a),
            (detail_note.id.clone(), detail_note),
        ]),
        ..Default::default()
    };

    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back");
    let index_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "pages/index.akdesign")
        .expect("index updated");
    let index_mod: ParsedModule =
        serde_json::from_slice(&index_write.contents).expect("parse index");
    assert!(
        index_mod
            .uses
            .iter()
            .any(|u| u.module_path == "pages/detail.akdesign" && u.alias == "detail")
    );
    assert!(
        !index_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/screen-a.akdesign")
    );
}
