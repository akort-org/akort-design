use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, ColorRgba, ModuleKind, NodeId, NodeKind, PageMeta, ParseMode, ParsedModule,
    PreservedFigData, SourceSpan, TextData, TextStyle, UseDecl,
};
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, link_project, load_project_graph,
    parse_manifest_toml, sha256_hex, validate_rel_module_path,
};
use tempfile::TempDir;

use crate::common::{
    JsonMockParser, make_artboard, make_button_component_module, make_node, make_tokens_module,
    solid_paint, write_module,
};

#[test]
fn folder_dag_and_module_content_violations_are_rejected() {
    let parser = JsonMockParser;

    // 1. tokens/ importing components/
    {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(MANIFEST_FILE, b"name = \"dag-test\"\n")
            .expect("manifest");
        write_module(
            &fs,
            "components/button.akdesign",
            &make_button_component_module(),
        );
        let mut bad_tokens = make_tokens_module();
        bad_tokens.uses.push(UseDecl {
            module_path: "components/button.akdesign".to_owned(),
            alias: "btn".to_owned(),
            span: None,
        });
        write_module(&fs, "tokens/bad.akdesign", &bad_tokens);

        let err = load_project_graph(&fs, &parser, "tokens/bad.akdesign", ParseMode::Strict)
            .expect_err("tokens -> components must fail");
        assert!(matches!(err, DesignError::Link(_)));
    }

    // 2. tokens/ containing nodes
    {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(MANIFEST_FILE, b"name = \"dag-test\"\n")
            .expect("manifest");
        let mut bad_tokens = make_tokens_module();
        bad_tokens.document.nodes.insert(
            NodeId::new("bad.frame"),
            make_node("bad.frame", NodeKind::Frame, "Illegal"),
        );
        write_module(&fs, "tokens/base.akdesign", &bad_tokens);

        let err = load_project_graph(&fs, &parser, "tokens/base.akdesign", ParseMode::Strict)
            .expect_err("tokens with nodes must fail");
        assert!(matches!(err, DesignError::Link(_)));
    }

    // 3. components/ containing an artboard
    {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(MANIFEST_FILE, b"name = \"dag-test\"\n")
            .expect("manifest");
        let bad_comp = ParsedModule {
            kind: ModuleKind::Component,
            document: AkDesignDocument {
                nodes: BTreeMap::from([(
                    NodeId::new("bad.artboard"),
                    make_artboard("bad.artboard", "Illegal Artboard"),
                )]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "components/bad.akdesign", &bad_comp);

        let err = load_project_graph(&fs, &parser, "components/bad.akdesign", ParseMode::Strict)
            .expect_err("components with artboard must fail");
        assert!(matches!(err, DesignError::Link(_)));
    }

    // 4. screens/ importing another screen
    {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(MANIFEST_FILE, b"name = \"dag-test\"\n")
            .expect("manifest");
        let screen_b = ParsedModule {
            kind: ModuleKind::Screen,
            document: AkDesignDocument {
                nodes: BTreeMap::from([(
                    NodeId::new("screen.b"),
                    make_artboard("screen.b", "Screen B"),
                )]),
                ..Default::default()
            },
            ..Default::default()
        };
        let screen_a = ParsedModule {
            kind: ModuleKind::Screen,
            uses: vec![UseDecl {
                module_path: "screens/b.akdesign".to_owned(),
                alias: "b".to_owned(),
                span: None,
            }],
            document: AkDesignDocument {
                nodes: BTreeMap::from([(
                    NodeId::new("screen.a"),
                    make_artboard("screen.a", "Screen A"),
                )]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "screens/b.akdesign", &screen_b);
        write_module(&fs, "screens/a.akdesign", &screen_a);

        let err = load_project_graph(&fs, &parser, "screens/a.akdesign", ParseMode::Strict)
            .expect_err("screens -> screens must fail");
        assert!(matches!(err, DesignError::Link(_)));
    }

    // 5. screens/ exceeding max_artboards_per_screen = 1 (and manifest validation for 0)
    {
        let zero_err = parse_manifest_toml("name = \"x\"\n[rules]\nmax_artboards_per_screen = 0\n")
            .expect_err("max_artboards_per_screen = 0 must fail");
        assert!(matches!(zero_err, DesignError::Validation(_)));

        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(MANIFEST_FILE, b"name = \"artboard-limit\"\n")
            .expect("manifest");
        let two_boards = ParsedModule {
            kind: ModuleKind::Screen,
            document: AkDesignDocument {
                nodes: BTreeMap::from([
                    (NodeId::new("home.one"), make_artboard("home.one", "One")),
                    (NodeId::new("home.two"), make_artboard("home.two", "Two")),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "screens/home.akdesign", &two_boards);

        let err = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
            .expect_err("2 artboards with default max=1 must fail");
        assert!(matches!(err, DesignError::Link(_)));

        fs.write_atomic(
            MANIFEST_FILE,
            b"name = \"artboard-limit\"\n[rules]\nmax_artboards_per_screen = 2\n",
        )
        .expect("update manifest");
        load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
            .expect("2 artboards allowed when max_artboards_per_screen = 2");
    }

    // 6. require_tokens = true rejecting hardcoded solid fill and hardcoded text color
    {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(
            MANIFEST_FILE,
            b"name = \"strict-tokens\"\n[rules]\nrequire_tokens = true\n",
        )
        .expect("manifest");
        write_module(&fs, "tokens/base.akdesign", &make_tokens_module());

        let mut hardcoded_fill_board = make_artboard("home.board", "Home");
        hardcoded_fill_board.fills = vec![solid_paint(ColorRgba::new(1.0, 0.0, 0.0, 1.0), None)];
        let screen_bad_fill = ParsedModule {
            kind: ModuleKind::Screen,
            document: AkDesignDocument {
                nodes: BTreeMap::from([(hardcoded_fill_board.id.clone(), hardcoded_fill_board)]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "screens/bad_fill.akdesign", &screen_bad_fill);
        let err = load_project_graph(&fs, &parser, "screens/bad_fill.akdesign", ParseMode::Strict)
            .expect_err("hardcoded fill must fail when require_tokens = true");
        assert!(matches!(err, DesignError::Link(_)));

        let mut board_text = make_artboard("home.board", "Home");
        board_text.children = vec![NodeId::new("home.title")];
        let mut hardcoded_text = make_node("home.title", NodeKind::Text, "Title");
        hardcoded_text.parent = Some(NodeId::new("home.board"));
        hardcoded_text.text = Some(TextData {
            content: "Hello".to_owned(),
            default_style: TextStyle {
                color: Some(ColorRgba::new(0.2, 0.2, 0.2, 1.0)),
                color_token: None,
                ..Default::default()
            },
            ..Default::default()
        });
        let screen_bad_text = ParsedModule {
            kind: ModuleKind::Screen,
            document: AkDesignDocument {
                nodes: BTreeMap::from([
                    (board_text.id.clone(), board_text),
                    (hardcoded_text.id.clone(), hardcoded_text),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "screens/bad_text.akdesign", &screen_bad_text);
        let err = load_project_graph(&fs, &parser, "screens/bad_text.akdesign", ParseMode::Strict)
            .expect_err("hardcoded text color must fail when require_tokens = true");
        assert!(matches!(err, DesignError::Link(_)));

        let mut good_board = make_artboard("home.board", "Home");
        good_board.fills = vec![solid_paint(
            ColorRgba::new(0.1, 0.3, 0.9, 1.0),
            Some("$t.primary"),
        )];
        good_board.children = vec![NodeId::new("home.title")];
        let mut good_text = make_node("home.title", NodeKind::Text, "Title");
        good_text.parent = Some(NodeId::new("home.board"));
        good_text.text = Some(TextData {
            content: "Hello".to_owned(),
            default_style: TextStyle {
                color: Some(ColorRgba::new(0.05, 0.05, 0.08, 1.0)),
                color_token: Some("$t.ink".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        });
        let screen_ok = ParsedModule {
            kind: ModuleKind::Screen,
            uses: vec![UseDecl {
                module_path: "tokens/base.akdesign".to_owned(),
                alias: "t".to_owned(),
                span: None,
            }],
            document: AkDesignDocument {
                nodes: BTreeMap::from([
                    (good_board.id.clone(), good_board),
                    (good_text.id.clone(), good_text),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "screens/good.akdesign", &screen_ok);
        let graph = load_project_graph(&fs, &parser, "screens/good.akdesign", ParseMode::Strict)
            .expect("tokenized screen passes require_tokens = true");
        link_project(graph).expect("tokenized screen links");
    }
}

#[test]
fn root_anchored_use_paths_reject_relative_and_absolute() {
    for bad in [
        "../tokens/base.akdesign",
        "./base.akdesign",
        "/abs/path.akdesign",
        "tokens/../components/a.akdesign",
        "tokens\\base.akdesign",
        "C:tokens/base.akdesign",
        "tokens//base.akdesign",
        "",
    ] {
        let err = validate_rel_module_path(bad).expect_err("must reject invalid module path");
        assert!(matches!(err, DesignError::Link(_)), "failed for {bad:?}");
    }

    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;
    fs.write_atomic(MANIFEST_FILE, b"name = \"path-check\"\n")
        .expect("manifest");

    for bad_use in [
        "../tokens/base.akdesign",
        "./base.akdesign",
        "/abs/path.akdesign",
    ] {
        let screen = ParsedModule {
            kind: ModuleKind::Screen,
            uses: vec![UseDecl {
                module_path: bad_use.to_owned(),
                alias: "t".to_owned(),
                span: None,
            }],
            document: AkDesignDocument {
                nodes: BTreeMap::from([(
                    NodeId::new("home.board"),
                    make_artboard("home.board", "Home"),
                )]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "screens/home.akdesign", &screen);
        let err = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
            .expect_err("non-root-anchored use must fail");
        assert!(
            matches!(err, DesignError::Link(_)),
            "expected Link error for {bad_use:?}"
        );
    }
}

#[test]
fn import_cycles_two_and_three_nodes_are_rejected() {
    let parser = JsonMockParser;

    // 2-node cycle: a -> b -> a
    {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(MANIFEST_FILE, b"name = \"cycle-2\"\n")
            .expect("manifest");

        let mod_a = ParsedModule {
            kind: ModuleKind::Component,
            uses: vec![UseDecl {
                module_path: "components/b.akdesign".to_owned(),
                alias: "b".to_owned(),
                span: None,
            }],
            document: AkDesignDocument {
                nodes: BTreeMap::from([(
                    NodeId::new("comp.a"),
                    make_node("comp.a", NodeKind::Component, "CompA"),
                )]),
                ..Default::default()
            },
            ..Default::default()
        };
        let mod_b = ParsedModule {
            kind: ModuleKind::Component,
            uses: vec![UseDecl {
                module_path: "components/a.akdesign".to_owned(),
                alias: "a".to_owned(),
                span: None,
            }],
            document: AkDesignDocument {
                nodes: BTreeMap::from([(
                    NodeId::new("comp.b"),
                    make_node("comp.b", NodeKind::Component, "CompB"),
                )]),
                ..Default::default()
            },
            ..Default::default()
        };
        write_module(&fs, "components/a.akdesign", &mod_a);
        write_module(&fs, "components/b.akdesign", &mod_b);

        let err = load_project_graph(&fs, &parser, "components/a.akdesign", ParseMode::Strict)
            .expect_err("2-node cycle must fail");
        assert!(matches!(err, DesignError::Link(_)));
        assert!(err.to_string().contains("cycle"));
    }

    // 3-node cycle: a -> b -> c -> a
    {
        let dir = TempDir::new().expect("temp dir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        fs.write_atomic(MANIFEST_FILE, b"name = \"cycle-3\"\n")
            .expect("manifest");

        for (file, next_file, alias, id, name) in [
            (
                "components/a.akdesign",
                "components/b.akdesign",
                "b",
                "comp.a",
                "CompA",
            ),
            (
                "components/b.akdesign",
                "components/c.akdesign",
                "c",
                "comp.b",
                "CompB",
            ),
            (
                "components/c.akdesign",
                "components/a.akdesign",
                "a",
                "comp.c",
                "CompC",
            ),
        ] {
            let module = ParsedModule {
                kind: ModuleKind::Component,
                uses: vec![UseDecl {
                    module_path: next_file.to_owned(),
                    alias: alias.to_owned(),
                    span: None,
                }],
                document: AkDesignDocument {
                    nodes: BTreeMap::from([(
                        NodeId::new(id),
                        make_node(id, NodeKind::Component, name),
                    )]),
                    ..Default::default()
                },
                ..Default::default()
            };
            write_module(&fs, file, &module);
        }

        let err = load_project_graph(&fs, &parser, "components/a.akdesign", ParseMode::Strict)
            .expect_err("3-node cycle must fail");
        assert!(matches!(err, DesignError::Link(_)));
        assert!(err.to_string().contains("cycle"));
    }
}

#[test]
fn p2_component_folder_rules_akdesign_extension_and_asset_resolution() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"p2-checks\"\n")
        .expect("manifest");

    let mut comp_with_collections = make_button_component_module();
    comp_with_collections.uses.clear();
    comp_with_collections.document.collections = make_tokens_module().document.collections;
    write_module(&fs, "components/bad_col.akdesign", &comp_with_collections);
    assert!(matches!(
        load_project_graph(
            &fs,
            &parser,
            "components/bad_col.akdesign",
            ParseMode::Strict
        ),
        Err(DesignError::Link(_))
    ));

    let mut comp_with_styles = make_button_component_module();
    comp_with_styles.uses.clear();
    comp_with_styles.document.styles = make_tokens_module().document.styles;
    write_module(&fs, "components/bad_style.akdesign", &comp_with_styles);
    assert!(matches!(
        load_project_graph(
            &fs,
            &parser,
            "components/bad_style.akdesign",
            ParseMode::Strict
        ),
        Err(DesignError::Link(_))
    ));

    let mut comp_with_explicit_page = make_button_component_module();
    comp_with_explicit_page.uses.clear();
    comp_with_explicit_page.document.pages = vec![PageMeta {
        id: NodeId::new("page.custom"),
        name: "Custom".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("button.root")],
    }];
    write_module(
        &fs,
        "components/bad_page.akdesign",
        &comp_with_explicit_page,
    );
    assert!(matches!(
        load_project_graph(
            &fs,
            &parser,
            "components/bad_page.akdesign",
            ParseMode::Strict
        ),
        Err(DesignError::Link(_))
    ));

    let mut comp_with_explicit_default_id = make_button_component_module();
    comp_with_explicit_default_id.uses.clear();
    comp_with_explicit_default_id.document.pages = vec![PageMeta {
        id: NodeId::new("page.default"),
        name: "Custom".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("button.root")],
    }];
    write_module(
        &fs,
        "components/bad_named_default.akdesign",
        &comp_with_explicit_default_id,
    );
    assert!(matches!(
        load_project_graph(
            &fs,
            &parser,
            "components/bad_named_default.akdesign",
            ParseMode::Strict
        ),
        Err(DesignError::Link(_))
    ));

    let explicit_default_page = ParsedModule {
        kind: ModuleKind::Page,
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.default"),
                name: "Custom".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            }],
            ..Default::default()
        },
        spans: BTreeMap::from([(
            NodeId::new("page.default"),
            SourceSpan {
                file: "pages/custom_default.akdesign".to_owned(),
                start_byte: 0,
                end_byte: 30,
                line: 5,
                col: 1,
            },
        )]),
        ..Default::default()
    };
    write_module(&fs, "pages/custom_default.akdesign", &explicit_default_page);
    let custom_page_graph = load_project_graph(
        &fs,
        &parser,
        "pages/custom_default.akdesign",
        ParseMode::Strict,
    )
    .expect("load explicit page.default");
    let custom_page_linked = link_project(custom_page_graph).expect("link explicit page.default");
    assert_eq!(custom_page_linked.document.pages.len(), 1);
    assert_eq!(custom_page_linked.document.pages[0].name, "Custom");
    let custom_span = custom_page_linked
        .source_index
        .node_to_file
        .get(&NodeId::new("page.default"))
        .expect("explicit page.default must keep its source span");
    assert_eq!(custom_span.file, "pages/custom_default.akdesign");
    assert_eq!(custom_span.line, 5);

    let parsed_explicit_page_one = akort_design::lang::parser::parse_source(
        "page \"Page 1\" id=\"page.default\" {}\n",
        Some("components/bad_explicit_page_one.akdesign"),
        ParseMode::Strict,
    )
    .expect("parse explicit Page 1 with page.default id");
    assert!(
        parsed_explicit_page_one
            .spans
            .contains_key(&NodeId::new("page.default"))
    );
    fs.write_atomic(
        "components/bad_explicit_page_one.akdesign",
        b"page \"Page 1\" id=\"page.default\" {}\n",
    )
    .expect("write explicit Page 1 in components");
    let real_parser = akort_design::lang::AkDesignParser::new();
    assert!(matches!(
        load_project_graph(
            &fs,
            &real_parser,
            "components/bad_explicit_page_one.akdesign",
            ParseMode::Strict
        ),
        Err(DesignError::Link(_))
    ));

    fs.write_atomic(
        "pages/explicit_page_one.akdesign",
        b"page \"Page 1\" id=\"page.default\" {}\n",
    )
    .expect("write explicit Page 1 in pages");
    let explicit_page_one_graph = load_project_graph(
        &fs,
        &real_parser,
        "pages/explicit_page_one.akdesign",
        ParseMode::Strict,
    )
    .expect("load explicit Page 1 in pages");
    let explicit_page_one_linked =
        link_project(explicit_page_one_graph).expect("link explicit Page 1 in pages");
    assert_eq!(explicit_page_one_linked.document.pages.len(), 1);
    let page_one_span = explicit_page_one_linked
        .source_index
        .node_to_file
        .get(&NodeId::new("page.default"))
        .expect("explicit Page 1 id=page.default must keep its source span");
    assert_eq!(page_one_span.file, "pages/explicit_page_one.akdesign");
    assert_eq!(page_one_span.line, 1);

    let mut comp_with_synthetic_page = make_button_component_module();
    comp_with_synthetic_page.uses.clear();
    comp_with_synthetic_page.document.pages = vec![PageMeta {
        id: NodeId::new("page.default"),
        name: "Page 1".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("button.root")],
    }];
    write_module(
        &fs,
        "components/ok_synthetic.akdesign",
        &comp_with_synthetic_page,
    );
    load_project_graph(
        &fs,
        &parser,
        "components/ok_synthetic.akdesign",
        ParseMode::Strict,
    )
    .expect("synthetic page.default is allowed in components/");

    fs.write_atomic("screens/home.txt", b"{}")
        .expect("write non-akdesign file");
    assert!(matches!(
        load_project_graph(&fs, &parser, "screens/home.txt", ParseMode::Strict),
        Err(DesignError::Link(_))
    ));

    let bad_use_ext = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "tokens/base.json".to_owned(),
            alias: "t".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            nodes: BTreeMap::from([(
                NodeId::new("home.board"),
                make_artboard("home.board", "Home"),
            )]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/bad_use_ext.akdesign", &bad_use_ext);
    assert!(matches!(
        load_project_graph(
            &fs,
            &parser,
            "screens/bad_use_ext.akdesign",
            ParseMode::Strict
        ),
        Err(DesignError::Link(_))
    ));

    fs.write_atomic("logo.png", b"root-logo")
        .expect("write root logo");
    fs.write_atomic("assets/logo.png", b"canonical-assets-logo")
        .expect("write assets logo");
    fs.write_atomic("root_only.png", b"root-only")
        .expect("write root-only asset");
    fs.write_atomic("assets/cafebabe.png", b"mapped-sha-asset")
        .expect("write sha asset");

    let preserved = PreservedFigData {
        asset_wire_to_sha256: BTreeMap::from([("wire_hash_01".to_owned(), "cafebabe".to_owned())]),
        ..Default::default()
    };
    fs.write_atomic(
        PRESERVATION_SIDECAR_PATH,
        &serde_json::to_vec(&preserved).expect("serialize preserved"),
    )
    .expect("write preservation sidecar");

    let mut asset_board = make_artboard("home.assets", "Assets");
    asset_board.children = vec![
        NodeId::new("home.logo"),
        NodeId::new("home.root-only"),
        NodeId::new("home.wire-mapped"),
    ];
    let mut img_logo = make_node("home.logo", NodeKind::Image, "Logo");
    img_logo.parent = Some(NodeId::new("home.assets"));
    img_logo.image_asset = Some("logo.png".to_owned());

    let mut img_root_only = make_node("home.root-only", NodeKind::Image, "Root Only");
    img_root_only.parent = Some(NodeId::new("home.assets"));
    img_root_only.image_asset = Some("root_only.png".to_owned());

    let mut img_wire = make_node("home.wire-mapped", NodeKind::Image, "Wire Mapped");
    img_wire.parent = Some(NodeId::new("home.assets"));
    img_wire.image_asset = Some("wire_hash_01".to_owned());

    let asset_screen = ParsedModule {
        kind: ModuleKind::Screen,
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (asset_board.id.clone(), asset_board),
                (img_logo.id.clone(), img_logo),
                (img_root_only.id.clone(), img_root_only),
                (img_wire.id.clone(), img_wire),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/assets.akdesign", &asset_screen);

    let asset_graph =
        load_project_graph(&fs, &parser, "screens/assets.akdesign", ParseMode::Strict)
            .expect("load asset graph");
    assert_eq!(
        asset_graph
            .asset_digests
            .get("assets/logo.png")
            .map(String::as_str),
        Some(sha256_hex(b"canonical-assets-logo").as_str())
    );
    assert!(!asset_graph.asset_digests.contains_key("logo.png"));
    assert!(!asset_graph.asset_digests.contains_key("root_only.png"));
    assert_eq!(
        asset_graph
            .asset_digests
            .get("assets/cafebabe.png")
            .map(String::as_str),
        Some(sha256_hex(b"mapped-sha-asset").as_str())
    );
}
