use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, WatchConfig, WorkspaceWatcher};
use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, DocumentColorProfile, FilePrecondition, ModuleKind, NodeId, NodeKind,
    PageMeta, ParseMode, ParsedModule, SourceSpan, UseDecl,
};
use akort_design::limits::{
    DesignLimits, HARD_MAX_NODES, MAX_PROJECT_FILES, MAX_PROJECT_TOTAL_BYTES,
};
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, PeekedManifestSnapshot, link_project,
    link_project_with_limits, load_preservation_sidecar_with_budget_and_limits, load_project_graph,
    load_project_graph_with_limits, parse_manifest_toml, sha256_hex,
};
use tempfile::TempDir;

use crate::common::{
    JsonMockParser, MemoryFs, make_artboard, make_node, make_tokens_module,
    setup_valid_split_project, write_module,
};

/// `large_file` as a default caller adopts it from a manifest, which cannot raise the scan caps.
fn large_file_from_manifest() -> DesignLimits {
    let default = DesignLimits::default();
    DesignLimits {
        max_kiwi_scan_bytes: default.max_kiwi_scan_bytes,
        max_kiwi_scan_records: default.max_kiwi_scan_records,
        ..DesignLimits::large_file()
    }
}

#[test]
fn enforces_max_project_files_and_total_bytes() {
    let parser = JsonMockParser;

    // Exceed MAX_PROJECT_FILES (manifest + 256 token modules = 257 files > 256)
    {
        let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        files.insert(
            MANIFEST_FILE.to_owned(),
            b"name = \"many-files\"\n".to_vec(),
        );
        let count = MAX_PROJECT_FILES;
        for i in 0..count {
            let mut m = ParsedModule {
                kind: ModuleKind::Token,
                ..Default::default()
            };
            if i + 1 < count {
                m.uses.push(UseDecl {
                    module_path: format!("tokens/t{}.akdesign", i + 1),
                    alias: "next".to_owned(),
                    span: None,
                });
            }
            files.insert(
                format!("tokens/t{i}.akdesign"),
                serde_json::to_vec(&m).expect("serialize token mod"),
            );
        }
        let fs = MemoryFs::new(files);
        let err = load_project_graph(&fs, &parser, "tokens/t0.akdesign", ParseMode::Strict)
            .expect_err("must enforce MAX_PROJECT_FILES");
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PROJECT_FILES",
                ..
            }
        ));
    }

    // Exceed MAX_PROJECT_TOTAL_BYTES (12 modules * 3 MiB = 36 MiB > 32 MiB, each < 4 MiB)
    {
        let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        files.insert(MANIFEST_FILE.to_owned(), b"name = \"big-bytes\"\n".to_vec());
        let chunk_size = 3 * 1024 * 1024;
        let module_count = (MAX_PROJECT_TOTAL_BYTES / chunk_size) + 2;
        for i in 0..module_count {
            let mut m = ParsedModule {
                kind: ModuleKind::Token,
                ..Default::default()
            };
            if i + 1 < module_count {
                m.uses.push(UseDecl {
                    module_path: format!("tokens/b{}.akdesign", i + 1),
                    alias: "next".to_owned(),
                    span: None,
                });
            }
            let mut bytes = serde_json::to_vec(&m).expect("serialize big token mod");
            if bytes.len() < chunk_size {
                bytes.resize(chunk_size, b' ');
            }
            files.insert(format!("tokens/b{i}.akdesign"), bytes);
        }
        let fs = MemoryFs::new(files);
        let err = load_project_graph(&fs, &parser, "tokens/b0.akdesign", ParseMode::Strict)
            .expect_err("must enforce MAX_PROJECT_TOTAL_BYTES");
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                ..
            }
        ));
    }
}

#[test]
fn manifest_color_profile_display_p3_and_page_ordering_and_membership() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    let manifest_toml = r#"
name = "p3-pages"
color_profile = "DisplayP3"
pages = ["pages/second.akdesign", "page.first"]
"#;
    fs.write_atomic(MANIFEST_FILE, manifest_toml.as_bytes())
        .expect("manifest");

    let mut home_board = make_artboard("screen.home", "Home");
    home_board.order_key = "B".to_owned();
    let home_screen = ParsedModule {
        kind: ModuleKind::Screen,
        document: AkDesignDocument {
            color_profile: DocumentColorProfile::Srgb,
            pages: vec![PageMeta {
                id: NodeId::new("page.default"),
                name: "Page 1".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("screen.home")],
            }],
            nodes: BTreeMap::from([(home_board.id.clone(), home_board)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &home_screen);

    let mut settings_board = make_artboard("screen.settings", "Settings");
    settings_board.order_key = "A".to_owned();
    let settings_screen = ParsedModule {
        kind: ModuleKind::Screen,
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.default"),
                name: "Page 1".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("screen.settings")],
            }],
            nodes: BTreeMap::from([(settings_board.id.clone(), settings_board)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/settings.akdesign", &settings_screen);

    let mut badge_comp = make_node("comp.badge", NodeKind::Component, "Badge");
    badge_comp.order_key = "C".to_owned();
    let badge_mod = ParsedModule {
        kind: ModuleKind::Component,
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.default"),
                name: "Page 1".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("comp.badge")],
            }],
            nodes: BTreeMap::from([(badge_comp.id.clone(), badge_comp)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "components/badge.akdesign", &badge_mod);

    let page_first = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![
            UseDecl {
                module_path: "screens/home.akdesign".to_owned(),
                alias: "home".to_owned(),
                span: None,
            },
            UseDecl {
                module_path: "components/badge.akdesign".to_owned(),
                alias: "badge".to_owned(),
                span: None,
            },
        ],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.first"),
                name: "First Page".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            }],
            ..Default::default()
        },
        spans: BTreeMap::from([(
            NodeId::new("page.first"),
            SourceSpan {
                file: String::new(),
                start_byte: 10,
                end_byte: 42,
                line: 3,
                col: 1,
            },
        )]),
        ..Default::default()
    };
    write_module(&fs, "pages/first.akdesign", &page_first);

    let page_second = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![UseDecl {
            module_path: "screens/settings.akdesign".to_owned(),
            alias: "settings".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.second"),
                name: "Second Page".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/second.akdesign", &page_second);

    let page_third = ParsedModule {
        kind: ModuleKind::Page,
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.third"),
                name: "Third Page".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/third.akdesign", &page_third);

    let whole_graph = load_project_graph(&fs, &parser, MANIFEST_FILE, ParseMode::Strict)
        .expect("load whole project");
    let linked = link_project(whole_graph).expect("link whole project");

    assert_eq!(
        linked.document.color_profile,
        DocumentColorProfile::DisplayP3
    );
    let page_ids: Vec<&str> = linked
        .document
        .pages
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(page_ids, vec!["page.second", "page.first", "page.third"]);
    assert!(!page_ids.contains(&"page.default"));

    assert_eq!(
        linked.document.pages[0].root_children,
        vec![NodeId::new("screen.settings")]
    );
    assert_eq!(
        linked.document.pages[1].root_children,
        vec![NodeId::new("screen.home")],
        "nothing states that the master lies on the page"
    );

    let first_span = linked
        .source_index
        .node_to_file
        .get(&NodeId::new("page.first"))
        .expect("page.first span");
    assert_eq!(first_span.file, "pages/first.akdesign");
    assert_eq!(first_span.line, 3);
    let second_span = linked
        .source_index
        .node_to_file
        .get(&NodeId::new("page.second"))
        .expect("page.second span");
    assert_eq!(second_span.file, "pages/second.akdesign");

    let single_page_graph =
        load_project_graph(&fs, &parser, "pages/first.akdesign", ParseMode::Strict)
            .expect("load single page entrypoint");
    let single_page_linked = link_project(single_page_graph).expect("link single page");
    assert!(
        single_page_linked
            .document
            .nodes
            .contains_key(&NodeId::new("comp.badge")),
        "page entrypoint must pack `use`d component modules"
    );
    assert_eq!(
        single_page_linked.document.pages[0].root_children,
        vec![NodeId::new("screen.home")],
        "nothing states that the master lies on the page"
    );
}

#[test]
fn page_root_ordering_preserves_interleaved_screens_and_off_artboard_layers() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    let manifest_with_order = r#"
name = "page-root-order-test"

[page_root_order]
"pages/main.akdesign" = ["screen.a", "page.note", "screen.b"]
"#;
    fs.write_atomic(MANIFEST_FILE, manifest_with_order.as_bytes())
        .expect("write manifest with page_root_order");

    let mut screen_a_board = make_artboard("screen.a", "Screen A");
    screen_a_board.order_key = "000000".to_owned();
    let screen_a = ParsedModule {
        kind: ModuleKind::Screen,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(screen_a_board.id.clone(), screen_a_board)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/a.akdesign", &screen_a);

    let mut screen_b_board = make_artboard("screen.b", "Screen B");
    screen_b_board.order_key = "000000".to_owned();
    let screen_b = ParsedModule {
        kind: ModuleKind::Screen,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(screen_b_board.id.clone(), screen_b_board)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/b.akdesign", &screen_b);

    let mut off_artboard = make_node("page.note", NodeKind::Text, "Off-Artboard Note");
    off_artboard.order_key = "000000".to_owned();
    let page = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![
            UseDecl {
                module_path: "screens/a.akdesign".to_owned(),
                alias: "a".to_owned(),
                span: None,
            },
            UseDecl {
                module_path: "screens/b.akdesign".to_owned(),
                alias: "b".to_owned(),
                span: None,
            },
        ],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.main"),
                name: "Main".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("page.note")],
            }],
            nodes: BTreeMap::from([(off_artboard.id.clone(), off_artboard)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/main.akdesign", &page);

    let expected = vec![
        NodeId::new("screen.a"),
        NodeId::new("page.note"),
        NodeId::new("screen.b"),
    ];

    let graph = load_project_graph(&fs, &parser, MANIFEST_FILE, ParseMode::Strict)
        .expect("load project graph with page_root_order");
    let linked = link_project(graph).expect("link project with page_root_order");
    assert_eq!(linked.document.pages[0].root_children, expected);

    // Without page_root_order, parser-synthesized 6-digit order keys preserve default order.
    fs.write_atomic(MANIFEST_FILE, b"name = \"page-root-order-test\"\n")
        .expect("write manifest without page_root_order");
    let synth_graph = load_project_graph(&fs, &parser, "pages/main.akdesign", ParseMode::Strict)
        .expect("load project graph with synthesized keys");
    let synth_linked = link_project(synth_graph).expect("link project with synthesized keys");
    assert_eq!(
        synth_linked.document.pages[0].root_children,
        vec![
            NodeId::new("page.note"),
            NodeId::new("screen.a"),
            NodeId::new("screen.b"),
        ]
    );

    // Without page_root_order, real persisted fractional order keys restore interleaved order.
    let mut screen_a_frac = make_artboard("screen.a", "Screen A");
    screen_a_frac.order_key = "H".to_owned();
    write_module(
        &fs,
        "screens/a.akdesign",
        &ParsedModule {
            kind: ModuleKind::Screen,
            document: AkDesignDocument {
                nodes: BTreeMap::from([(screen_a_frac.id.clone(), screen_a_frac)]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut screen_b_frac = make_artboard("screen.b", "Screen B");
    screen_b_frac.order_key = "X".to_owned();
    write_module(
        &fs,
        "screens/b.akdesign",
        &ParsedModule {
            kind: ModuleKind::Screen,
            document: AkDesignDocument {
                nodes: BTreeMap::from([(screen_b_frac.id.clone(), screen_b_frac)]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut off_artboard_frac = make_node("page.note", NodeKind::Text, "Off-Artboard Note");
    off_artboard_frac.order_key = "P".to_owned();
    write_module(
        &fs,
        "pages/main.akdesign",
        &ParsedModule {
            kind: ModuleKind::Page,
            uses: vec![
                UseDecl {
                    module_path: "screens/a.akdesign".to_owned(),
                    alias: "a".to_owned(),
                    span: None,
                },
                UseDecl {
                    module_path: "screens/b.akdesign".to_owned(),
                    alias: "b".to_owned(),
                    span: None,
                },
            ],
            document: AkDesignDocument {
                pages: vec![PageMeta {
                    id: NodeId::new("page.main"),
                    name: "Main".to_owned(),
                    background: None,
                    background_token: None,
                    root_children: vec![NodeId::new("page.note")],
                }],
                nodes: BTreeMap::from([(off_artboard_frac.id.clone(), off_artboard_frac)]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let frac_graph = load_project_graph(&fs, &parser, "pages/main.akdesign", ParseMode::Strict)
        .expect("load project graph with fractional keys");
    let frac_linked = link_project(frac_graph).expect("link project with fractional keys");
    assert_eq!(frac_linked.document.pages[0].root_children, expected);
}

#[test]
fn parse_manifest_toml_validates_and_clamps_limits_table() {
    let loaded = parse_manifest_toml("name = \"large\"\n[limits]\nprofile = \"large_file\"\n")
        .expect("valid large_file limits manifest");
    assert_eq!(
        loaded.validated_limits().expect("valid limits"),
        Some(DesignLimits::large_file())
    );

    let clamped = parse_manifest_toml("name = \"clamped\"\n[limits]\nmax_nodes = 999999999\n")
        .expect("over-ceiling value should clamp");
    assert_eq!(
        clamped
            .validated_limits()
            .expect("valid clamped limits")
            .expect("some limits")
            .max_nodes,
        HARD_MAX_NODES
    );

    let zero_err = parse_manifest_toml("name = \"zero\"\n[limits]\nmax_nodes = 0\n")
        .expect_err("max_nodes = 0 must fail");
    assert!(
        matches!(zero_err, DesignError::Validation(ref msg) if msg.contains("max_nodes")),
        "expected Validation mentioning max_nodes, got {zero_err:?}"
    );

    let unknown_err = parse_manifest_toml("name = \"unknown\"\n[limits]\nbogus_limit = 5\n")
        .expect_err("unknown [limits] key must fail");
    assert!(matches!(unknown_err, DesignError::Validation(_)));

    let snapshot = PeekedManifestSnapshot {
        manifest_precondition: FilePrecondition::Absent,
        manifest_sha256: None,
        effective_limits: DesignLimits::default(),
        raised_limits: None,
    };
    assert_eq!(snapshot.manifest_precondition, FilePrecondition::Absent);
    assert!(snapshot.manifest_sha256.is_none());
    assert_eq!(snapshot.effective_limits, DesignLimits::default());
}

#[test]
fn load_project_graph_with_limits_validates_raw_manifest_sha_before_toml_parse() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;
    let limits = DesignLimits::default();

    let manifest_toml = "name = \"sha-check\"\n";
    fs.write_atomic(MANIFEST_FILE, manifest_toml.as_bytes())
        .expect("write manifest");
    write_module(&fs, "tokens/colors.akdesign", &make_tokens_module());
    let expected_sha = sha256_hex(manifest_toml.as_bytes());
    let match_sha = Some(Some(expected_sha.as_str()));

    load_project_graph_with_limits(
        &fs,
        &parser,
        MANIFEST_FILE,
        ParseMode::Strict,
        None,
        &limits,
        match_sha,
    )
    .expect("matching manifest sha should succeed");

    fs.write_atomic(MANIFEST_FILE, b"name = [unterminated")
        .expect("overwrite malformed toml");
    let mismatch_err = load_project_graph_with_limits(
        &fs,
        &parser,
        MANIFEST_FILE,
        ParseMode::Strict,
        None,
        &limits,
        match_sha,
    )
    .expect_err("raw sha mismatch must fail before TOML parse");
    assert!(matches!(mismatch_err, DesignError::Merge(_)));

    fs.write_atomic(MANIFEST_FILE, &[b'x'; 128])
        .expect("overwrite oversized manifest");
    let tight_source = DesignLimits {
        max_source_bytes: 64,
        ..limits
    };
    let oversized_err = load_project_graph_with_limits(
        &fs,
        &parser,
        MANIFEST_FILE,
        ParseMode::Strict,
        None,
        &tight_source,
        match_sha,
    )
    .expect_err("oversized manifest replacement must fail with Merge");
    assert!(matches!(oversized_err, DesignError::Merge(_)));

    let unexpected_present_err = load_project_graph_with_limits(
        &fs,
        &parser,
        MANIFEST_FILE,
        ParseMode::Strict,
        None,
        &limits,
        Some(None),
    )
    .expect_err("existing manifest must fail when expecting absent");
    assert!(matches!(unexpected_present_err, DesignError::Merge(_)));

    let solo_dir = TempDir::new().expect("solo temp dir");
    let solo_fs = JailedFs::new(solo_dir.path()).expect("solo jailed fs");
    let solo_entry = "screens/solo.akdesign";
    let solo_mod = ParsedModule {
        kind: ModuleKind::SingleFile,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(
                NodeId::new("solo.board"),
                make_artboard("solo.board", "Solo"),
            )]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&solo_fs, solo_entry, &solo_mod);

    load_project_graph_with_limits(
        &solo_fs,
        &parser,
        solo_entry,
        ParseMode::Strict,
        None,
        &limits,
        Some(None),
    )
    .expect("absent manifest should succeed when expecting None");
    let missing_err = load_project_graph_with_limits(
        &solo_fs,
        &parser,
        solo_entry,
        ParseMode::Strict,
        None,
        &limits,
        match_sha,
    )
    .expect_err("absent manifest must fail when expecting a sha");
    assert!(matches!(missing_err, DesignError::Merge(_)));
}

#[test]
fn load_and_link_project_with_limits_honors_custom_caps() {
    let dir = TempDir::new().expect("temp dir");
    let fs = setup_valid_split_project(&dir);
    let parser = JsonMockParser;
    let large = DesignLimits::large_file();

    let tiny_files = DesignLimits {
        max_project_files: 1,
        ..DesignLimits::default()
    };
    let files_err = load_project_graph_with_limits(
        &fs,
        &parser,
        "screens/home.akdesign",
        ParseMode::Strict,
        None,
        &tiny_files,
        None,
    )
    .expect_err("max_project_files = 1 must reject split project");
    assert!(matches!(
        files_err,
        DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            max: 1,
            ..
        }
    ));

    let tiny_bytes = DesignLimits {
        max_project_total_bytes: 4,
        ..DesignLimits::default()
    };
    let sidecar_err = load_preservation_sidecar_with_budget_and_limits(
        &fs,
        PRESERVATION_SIDECAR_PATH,
        None,
        &tiny_bytes,
    )
    .expect_err("max_project_total_bytes = 4 must reject sidecar");
    assert!(matches!(
        sidecar_err,
        DesignError::LimitExceeded {
            limit: "read_bytes",
            max: 4,
            ..
        }
    ));
    let sidecar_ok = load_preservation_sidecar_with_budget_and_limits(
        &fs,
        PRESERVATION_SIDECAR_PATH,
        None,
        &large,
    )
    .expect("large_file limits should load sidecar");
    assert!(sidecar_ok.is_some());

    let tiny_nodes = DesignLimits {
        max_nodes: 1,
        ..DesignLimits::default()
    };
    let graph_for_err = load_project_graph_with_limits(
        &fs,
        &parser,
        "screens/home.akdesign",
        ParseMode::Strict,
        None,
        &large,
        None,
    )
    .expect("load project graph for tiny max_nodes test");
    let nodes_err = link_project_with_limits(graph_for_err, &tiny_nodes)
        .expect_err("max_nodes = 1 must reject split project");
    assert!(matches!(
        nodes_err,
        DesignError::LimitExceeded {
            limit: "MAX_NODES",
            max: 1,
            ..
        }
    ));

    let graph_for_ok = load_project_graph_with_limits(
        &fs,
        &parser,
        "screens/home.akdesign",
        ParseMode::Strict,
        None,
        &large,
        None,
    )
    .expect("load project graph for large_file link");
    link_project_with_limits(graph_for_ok, &large)
        .expect("large_file limits should link split project");
}

#[test]
fn legacy_load_project_graph_preserves_jailed_fs_limits() {
    let dir = TempDir::new().expect("temp dir");
    let setup_fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;
    setup_fs
        .write_atomic(MANIFEST_FILE, b"name = \"legacy-caps\"\n")
        .expect("write manifest");
    write_module(&setup_fs, "tokens/a.akdesign", &make_tokens_module());
    write_module(&setup_fs, "tokens/b.akdesign", &make_tokens_module());

    let tight_limits = DesignLimits {
        max_project_files: 1,
        ..DesignLimits::default()
    };
    let tight_fs = JailedFs::new_with_limits(dir.path(), tight_limits).expect("tight jailed fs");
    let legacy_err = load_project_graph(&tight_fs, &parser, MANIFEST_FILE, ParseMode::Strict)
        .expect_err("legacy load must preserve JailedFs max_project_files cap");
    assert!(matches!(
        legacy_err,
        DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            max: 1,
            ..
        }
    ));

    load_project_graph_with_limits(
        &tight_fs,
        &parser,
        MANIFEST_FILE,
        ParseMode::Strict,
        None,
        &DesignLimits::default(),
        None,
    )
    .expect("explicit limits load must override JailedFs backend cap");
}

#[test]
fn resolve_with_manifest_never_raises_explicit_lower_caller_limit() {
    let def = DesignLimits::default();
    let large = DesignLimits::large_file();
    let low_caller = DesignLimits {
        max_project_files: def.max_project_files - 10,
        max_project_total_bytes: def.max_project_total_bytes - 1024,
        max_nodes: def.max_nodes - 100,
        max_artboards: def.max_artboards - 8,
        max_source_bytes: def.max_source_bytes - 1024,
        max_peak_request_bytes: def.max_peak_request_bytes - 4096,
        ..def
    };

    let resolved_allowed = DesignLimits::resolve_with_manifest(&low_caller, true, Some(&large));
    assert_eq!(
        resolved_allowed.max_project_files,
        low_caller.max_project_files
    );
    assert_eq!(
        resolved_allowed.max_project_total_bytes,
        low_caller.max_project_total_bytes
    );
    assert_eq!(resolved_allowed.max_nodes, low_caller.max_nodes);
    assert_eq!(resolved_allowed.max_artboards, low_caller.max_artboards);
    assert_eq!(
        resolved_allowed.max_source_bytes,
        low_caller.max_source_bytes
    );
    assert_eq!(
        resolved_allowed.max_peak_request_bytes,
        low_caller.max_peak_request_bytes
    );

    let tighter_manifest = DesignLimits {
        max_project_files: 16,
        max_project_total_bytes: 512,
        max_nodes: 32,
        max_artboards: 4,
        max_source_bytes: 256,
        max_peak_request_bytes: 1024,
        ..def
    };
    let resolved_tighter =
        DesignLimits::resolve_with_manifest(&low_caller, true, Some(&tighter_manifest));
    assert_eq!(resolved_tighter.max_project_files, 16);
    assert_eq!(resolved_tighter.max_project_total_bytes, 512);
    assert_eq!(resolved_tighter.max_nodes, 32);
    assert_eq!(resolved_tighter.max_artboards, 4);
    assert_eq!(resolved_tighter.max_source_bytes, 256);
    assert_eq!(resolved_tighter.max_peak_request_bytes, 1024);

    let resolved_denied = DesignLimits::resolve_with_manifest(&def, false, Some(&large));
    assert_eq!(resolved_denied, def);
    let resolved_default_adopts = DesignLimits::resolve_with_manifest(&def, true, Some(&large));
    assert_eq!(resolved_default_adopts, large_file_from_manifest());
    let higher_caller = DesignLimits {
        max_artboards: large.max_artboards + 100,
        ..def
    };
    assert_eq!(
        DesignLimits::resolve_with_manifest(&higher_caller, true, Some(&large)).max_artboards,
        higher_caller.max_artboards
    );
    assert_eq!(
        DesignLimits::resolve_with_manifest(&higher_caller, false, Some(&large)).max_artboards,
        large.max_artboards
    );
}

#[test]
fn peek_to_load_manifest_toctou_fails_with_merge() {
    let parser = JsonMockParser;
    let entry = "screens/solo.akdesign";
    let solo_mod = ParsedModule {
        kind: ModuleKind::SingleFile,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(
                NodeId::new("solo.board"),
                make_artboard("solo.board", "Solo"),
            )]),
            ..Default::default()
        },
        ..Default::default()
    };

    let assert_stale = |fs: &JailedFs, snap: &PeekedManifestSnapshot| {
        let res = load_project_graph_with_limits(
            fs,
            &parser,
            entry,
            ParseMode::Strict,
            None,
            &snap.effective_limits,
            Some(snap.manifest_sha256.as_deref()),
        );
        assert!(matches!(res, Err(DesignError::Merge(_))), "got {res:?}");
    };
    let absent_dir = TempDir::new().expect("absent dir");
    let absent_fs = JailedFs::new(absent_dir.path()).expect("absent fs");
    write_module(&absent_fs, entry, &solo_mod);
    let absent_snap = DesignEngine::new(absent_dir.path())
        .expect("absent engine")
        .peek_manifest_snapshot()
        .expect("peek absent snapshot");
    assert_eq!(absent_snap.effective_limits, DesignLimits::default());
    assert!(absent_snap.manifest_sha256.is_none());
    absent_fs
        .write_atomic(MANIFEST_FILE, b"name = \"Appeared\"\n")
        .expect("create manifest after peek");
    assert_stale(&absent_fs, &absent_snap);

    let present_dir = TempDir::new().expect("present dir");
    let present_fs = JailedFs::new(present_dir.path()).expect("present fs");
    let manifest = b"name = \"Present\"\n[limits]\nprofile = \"large_file\"\n";
    present_fs
        .write_atomic(MANIFEST_FILE, manifest)
        .expect("write manifest");
    write_module(&present_fs, entry, &solo_mod);
    let peeked = DesignEngine::new(present_dir.path())
        .expect("present engine")
        .peek_manifest_snapshot()
        .expect("peek present snapshot");
    assert_eq!(peeked.effective_limits, large_file_from_manifest());

    present_fs
        .write_atomic(MANIFEST_FILE, b"name = [broken")
        .expect("corrupt manifest after peek");
    assert_stale(&present_fs, &peeked);

    std::fs::remove_file(present_dir.path().join(MANIFEST_FILE)).expect("delete manifest");
    assert_stale(&present_fs, &peeked);
}

#[test]
fn watcher_new_with_limits_and_exact_byte_boundary() {
    let dir = TempDir::new().expect("watcher tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let manifest = b"name = \"exact\"\n";
    fs.write_atomic(MANIFEST_FILE, manifest).expect("manifest");
    let exact = DesignLimits {
        max_project_total_bytes: manifest.len(),
        max_project_files: 2,
        ..DesignLimits::default()
    };
    let mut watcher = WorkspaceWatcher::new_with_limits(&fs, WatchConfig::default(), &exact)
        .expect("exact manifest bytes should fit");
    assert_eq!(watcher.limits().max_project_total_bytes, manifest.len());
    assert_eq!(watcher.limits().max_project_files, 2);

    fs.write_atomic("empty.akdesign", b"").expect("0-byte file");
    let added = watcher
        .poll_changes(&fs)
        .expect("0-byte file at exact cap must pass");
    assert_eq!(added.added, vec!["empty.akdesign"]);

    fs.write_atomic("empty.akdesign", b"x")
        .expect("1-byte overflow");
    assert!(matches!(
        watcher.poll_changes(&fs),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            ..
        })
    ));
    fs.write_atomic("empty.akdesign", b"")
        .expect("restore 0-byte");
    fs.write_atomic("extra.akdesign", b"")
        .expect("3rd 0-byte file");
    assert!(matches!(
        watcher.poll_changes(&fs),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            ..
        })
    ));
}
