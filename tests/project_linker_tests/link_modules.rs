use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, ColorRgba, GradientStop, ModuleKind, NodeId, NodeKind, Paint, PaintKind,
    ParseMode, ParsedModule, TextData, TextStyle, Transform2D, UseDecl, VariableBindings,
    VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, WireGuid,
};
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, link_project, load_project_graph,
};
use tempfile::TempDir;

use crate::common::{
    JsonMockParser, make_artboard, make_node, make_tokens_module, setup_valid_split_project,
    solid_paint, write_module,
};

#[test]
fn valid_multi_file_split_project_links_and_packs_transitively() {
    let dir = TempDir::new().expect("temp dir");
    let fs = setup_valid_split_project(&dir);
    let parser = JsonMockParser;

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load project graph");
    assert!(!graph.manifest.is_single_file);
    assert_eq!(graph.manifest.manifest.name, "demo-app");

    let tok_pos = graph
        .topo_order
        .iter()
        .position(|p| p == "tokens/base.akdesign")
        .expect("tokens in topo");
    let btn_pos = graph
        .topo_order
        .iter()
        .position(|p| p == "components/button.akdesign")
        .expect("button in topo");
    let card_pos = graph
        .topo_order
        .iter()
        .position(|p| p == "components/card.akdesign")
        .expect("card in topo");
    let screen_pos = graph
        .topo_order
        .iter()
        .position(|p| p == "screens/home.akdesign")
        .expect("screen in topo");
    assert!(tok_pos < btn_pos && btn_pos < card_pos && card_pos < screen_pos);
    assert!(
        graph
            .sidecar_digests
            .contains_key(PRESERVATION_SIDECAR_PATH)
    );
    assert!(graph.asset_digests.contains_key("assets/hero.png"));

    let linked = link_project(graph).expect("link project");
    assert_eq!(linked.document.name, "demo-app");
    assert!(linked.document.collections.contains_key("brand"));
    assert!(linked.document.styles.contains_key("heading"));
    assert!(linked.document.preserved.is_some());
    assert_eq!(
        linked
            .document
            .preserved
            .as_ref()
            .expect("preserved")
            .container_version,
        21
    );

    let card_comp = linked
        .document
        .nodes
        .get(&NodeId::new("card.root"))
        .expect("packed card component");
    assert_eq!(card_comp.kind, NodeKind::Component);
    assert_eq!(card_comp.wire_guid, Some(WireGuid::new(3, 20)));

    let btn_comp = linked
        .document
        .nodes
        .get(&NodeId::new("button.root"))
        .expect("transitively packed button component");
    assert_eq!(btn_comp.kind, NodeKind::Component);
    assert_eq!(btn_comp.wire_guid, Some(WireGuid::new(2, 10)));

    let card_inst = linked
        .document
        .nodes
        .get(&NodeId::new("home.card-inst"))
        .expect("card instance");
    assert_eq!(card_inst.kind, NodeKind::Instance);
    assert_eq!(card_inst.component_id, Some(NodeId::new("card.root")));
    assert_eq!(
        card_inst
            .variable_bindings
            .fields
            .get("gap")
            .map(String::as_str),
        Some("brand.space.md")
    );
    assert_eq!(
        card_inst.style_refs.get("text").map(String::as_str),
        Some("heading")
    );

    let nested_btn_inst = linked
        .document
        .nodes
        .get(&NodeId::new("card.cta"))
        .expect("nested button instance");
    assert_eq!(
        nested_btn_inst.component_id,
        Some(NodeId::new("button.root"))
    );

    assert_eq!(
        linked
            .source_index
            .node_to_file
            .get(&NodeId::new("home.artboard"))
            .map(|s| s.file.as_str()),
        Some("screens/home.akdesign")
    );
    assert_eq!(
        linked
            .source_index
            .component_files
            .get("button.root")
            .map(String::as_str),
        Some("components/button.akdesign")
    );
    assert_eq!(
        linked
            .source_index
            .component_files
            .get("card.root")
            .map(String::as_str),
        Some("components/card.akdesign")
    );
    assert!(linked.source_index.all_files.contains(MANIFEST_FILE));
    assert!(
        linked
            .source_index
            .all_files
            .contains(PRESERVATION_SIDECAR_PATH)
    );
    assert!(linked.source_index.all_files.contains("assets/hero.png"));

    let prov = linked.document.provenance.as_ref().expect("provenance");
    assert_eq!(prov.root_manifest.as_deref(), Some(MANIFEST_FILE));
    assert!(prov.module_files.contains_key("tokens/base.akdesign"));

    let whole_graph = load_project_graph(&fs, &parser, MANIFEST_FILE, ParseMode::Strict)
        .expect("whole project discovery");
    assert!(whole_graph.modules.contains_key("pages/overview.akdesign"));
    let whole_linked = link_project(whole_graph).expect("link whole project");
    assert!(
        whole_linked
            .document
            .nodes
            .contains_key(&NodeId::new("overview.section"))
    );
    assert!(
        whole_linked
            .document
            .nodes
            .contains_key(&NodeId::new("home.artboard"))
    );
}

#[test]
fn token_and_style_alias_resolution_and_errors() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"alias-test\"\n")
        .expect("manifest");
    write_module(&fs, "tokens/base.akdesign", &make_tokens_module());

    let mut board = make_artboard("home.board", "Home");
    board.children = vec![NodeId::new("home.label")];
    board.fills = vec![
        solid_paint(ColorRgba::new(0.1, 0.3, 0.9, 1.0), Some("$t.primary")),
        Paint {
            visible: true,
            opacity: 1.0,
            kind: PaintKind::GradientLinear {
                stops: vec![GradientStop {
                    position: 0.0,
                    color: ColorRgba::new(0.9, 0.2, 0.4, 1.0),
                    token_ref: Some("$t.brand.accent".to_owned()),
                }],
                transform: Transform2D::identity(),
                interpolation: Default::default(),
            },
            ..Default::default()
        },
    ];
    board.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("padding".to_owned(), "$t.space.md".to_owned())]),
    };

    let mut label = make_node("home.label", NodeKind::Text, "Heading");
    label.parent = Some(NodeId::new("home.board"));
    label.style_refs = BTreeMap::from([("text".to_owned(), "@t.heading".to_owned())]);
    label.text = Some(TextData {
        content: "Welcome".to_owned(),
        default_style: TextStyle {
            color_token: Some("$t.ink".to_owned()),
            ..Default::default()
        },
        ..Default::default()
    });

    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "tokens/base.akdesign".to_owned(),
            alias: "t".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            nodes: BTreeMap::from([(board.id.clone(), board), (label.id.clone(), label)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load alias graph");
    let linked = link_project(graph).expect("link alias project");

    let linked_board = linked
        .document
        .nodes
        .get(&NodeId::new("home.board"))
        .expect("board");
    assert_eq!(
        linked_board
            .variable_bindings
            .fields
            .get("padding")
            .map(String::as_str),
        Some("brand.space.md")
    );
    match &linked_board.fills[0].kind {
        PaintKind::Solid { token_ref, .. } => {
            assert_eq!(token_ref.as_deref(), Some("brand.primary"))
        }
        other => panic!("expected solid paint, got {other:?}"),
    }
    match &linked_board.fills[1].kind {
        PaintKind::GradientLinear { stops, .. } => {
            assert_eq!(stops[0].token_ref.as_deref(), Some("brand.accent"));
        }
        other => panic!("expected linear gradient, got {other:?}"),
    }

    let linked_label = linked
        .document
        .nodes
        .get(&NodeId::new("home.label"))
        .expect("label");
    assert_eq!(
        linked_label
            .text
            .as_ref()
            .and_then(|t| t.default_style.color_token.as_deref()),
        Some("brand.ink")
    );
    assert_eq!(
        linked_label.style_refs.get("text").map(String::as_str),
        Some("heading")
    );

    // Unknown alias in token ref
    let mut bad_alias = screen.clone();
    bad_alias
        .document
        .nodes
        .get_mut(&NodeId::new("home.board"))
        .expect("board")
        .variable_bindings
        .fields
        .insert("padding".to_owned(), "$missing.space.md".to_owned());
    write_module(&fs, "screens/bad_alias.akdesign", &bad_alias);
    let g = load_project_graph(
        &fs,
        &parser,
        "screens/bad_alias.akdesign",
        ParseMode::Strict,
    )
    .expect("load bad alias");
    assert!(matches!(link_project(g), Err(DesignError::Link(_))));

    // Unknown token in known alias
    let mut bad_token = screen.clone();
    bad_token
        .document
        .nodes
        .get_mut(&NodeId::new("home.board"))
        .expect("board")
        .variable_bindings
        .fields
        .insert("padding".to_owned(), "$t.does-not-exist".to_owned());
    write_module(&fs, "screens/bad_token.akdesign", &bad_token);
    let g = load_project_graph(
        &fs,
        &parser,
        "screens/bad_token.akdesign",
        ParseMode::Strict,
    )
    .expect("load bad token");
    assert!(matches!(link_project(g), Err(DesignError::Link(_))));

    // Unknown style in known alias
    let mut bad_style = screen;
    bad_style
        .document
        .nodes
        .get_mut(&NodeId::new("home.label"))
        .expect("label")
        .style_refs
        .insert("text".to_owned(), "@t.unknown-style".to_owned());
    write_module(&fs, "screens/bad_style.akdesign", &bad_style);
    let g = load_project_graph(
        &fs,
        &parser,
        "screens/bad_style.akdesign",
        ParseMode::Strict,
    )
    .expect("load bad style");
    assert!(matches!(link_project(g), Err(DesignError::Link(_))));
}

#[test]
fn sigil_free_and_sigil_prefixed_token_and_style_alias_resolution() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"sigil-free-test\"\n")
        .expect("manifest");
    write_module(&fs, "tokens/base.akdesign", &make_tokens_module());

    let mut semantic_vars = BTreeMap::new();
    semantic_vars.insert(
        "action".to_owned(),
        VariableDef {
            name: "action".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "light".to_owned(),
                VariableValue::Alias {
                    collection: "base".to_owned(),
                    name: "primary".to_owned(),
                },
            )]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    semantic_vars.insert(
        "highlight".to_owned(),
        VariableDef {
            name: "highlight".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "light".to_owned(),
                VariableValue::Alias {
                    collection: "semantic".to_owned(),
                    name: "base.accent".to_owned(),
                },
            )]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    let semantic_tokens = ParsedModule {
        kind: ModuleKind::Token,
        uses: vec![UseDecl {
            module_path: "tokens/base.akdesign".to_owned(),
            alias: "base".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            collections: BTreeMap::from([(
                "semantic".to_owned(),
                VariableCollection {
                    name: "semantic".to_owned(),
                    default_mode: "light".to_owned(),
                    modes: vec![VariableMode {
                        id: "light".to_owned(),
                        name: "Light".to_owned(),
                    }],
                    variables: semantic_vars,
                },
            )]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "tokens/semantic.akdesign", &semantic_tokens);

    let mut board = make_artboard("home.board", "Home");
    board.children = vec![NodeId::new("home.label"), NodeId::new("home.compat")];
    board.fills = vec![
        solid_paint(ColorRgba::new(0.1, 0.3, 0.9, 1.0), Some("t.primary")),
        Paint {
            visible: true,
            opacity: 1.0,
            kind: PaintKind::GradientLinear {
                stops: vec![GradientStop {
                    position: 0.0,
                    color: ColorRgba::new(0.9, 0.2, 0.4, 1.0),
                    token_ref: Some("t.brand.accent".to_owned()),
                }],
                transform: Transform2D::identity(),
                interpolation: Default::default(),
            },
            ..Default::default()
        },
    ];
    board.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("padding".to_owned(), "t.space.md".to_owned())]),
    };

    let mut label = make_node("home.label", NodeKind::Text, "Heading");
    label.parent = Some(NodeId::new("home.board"));
    label.style_refs = BTreeMap::from([("text".to_owned(), "sem.heading".to_owned())]);
    label.text = Some(TextData {
        content: "Welcome".to_owned(),
        default_style: TextStyle {
            color_token: Some("t.ink".to_owned()),
            ..Default::default()
        },
        ..Default::default()
    });

    let mut compat = make_node("home.compat", NodeKind::Text, "Compat");
    compat.parent = Some(NodeId::new("home.board"));
    compat.fills = vec![solid_paint(
        ColorRgba::new(0.1, 0.3, 0.9, 1.0),
        Some("$t.primary"),
    )];
    compat.style_refs = BTreeMap::from([("text".to_owned(), "@t.heading".to_owned())]);

    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![
            UseDecl {
                module_path: "tokens/base.akdesign".to_owned(),
                alias: "t".to_owned(),
                span: None,
            },
            UseDecl {
                module_path: "tokens/semantic.akdesign".to_owned(),
                alias: "sem".to_owned(),
                span: None,
            },
        ],
        document: AkDesignDocument {
            nodes: BTreeMap::from([
                (board.id.clone(), board),
                (label.id.clone(), label),
                (compat.id.clone(), compat),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load sigil-free graph");
    let linked = link_project(graph).expect("link sigil-free project");

    let linked_board = linked
        .document
        .nodes
        .get(&NodeId::new("home.board"))
        .expect("board");
    assert_eq!(
        linked_board
            .variable_bindings
            .fields
            .get("padding")
            .map(String::as_str),
        Some("brand.space.md")
    );
    match &linked_board.fills[0].kind {
        PaintKind::Solid { token_ref, .. } => {
            assert_eq!(token_ref.as_deref(), Some("brand.primary"));
        }
        other => panic!("expected solid paint, got {other:?}"),
    }
    match &linked_board.fills[1].kind {
        PaintKind::GradientLinear { stops, .. } => {
            assert_eq!(stops[0].token_ref.as_deref(), Some("brand.accent"));
        }
        other => panic!("expected gradient paint, got {other:?}"),
    }

    let linked_label = linked
        .document
        .nodes
        .get(&NodeId::new("home.label"))
        .expect("label");
    assert_eq!(
        linked_label
            .text
            .as_ref()
            .and_then(|t| t.default_style.color_token.as_deref()),
        Some("brand.ink")
    );
    assert_eq!(
        linked_label.style_refs.get("text").map(String::as_str),
        Some("heading")
    );

    let linked_compat = linked
        .document
        .nodes
        .get(&NodeId::new("home.compat"))
        .expect("compat");
    assert_eq!(
        linked_compat.style_refs.get("text").map(String::as_str),
        Some("heading")
    );
    match &linked_compat.fills[0].kind {
        PaintKind::Solid { token_ref, .. } => {
            assert_eq!(token_ref.as_deref(), Some("brand.primary"));
        }
        other => panic!("expected solid paint, got {other:?}"),
    }

    let sem_col = linked
        .document
        .collections
        .get("semantic")
        .expect("semantic collection");
    assert_eq!(
        sem_col.variables["action"].values_by_mode.get("light"),
        Some(&VariableValue::Alias {
            collection: "brand".to_owned(),
            name: "primary".to_owned(),
        })
    );
    assert_eq!(
        sem_col.variables["highlight"].values_by_mode.get("light"),
        Some(&VariableValue::Alias {
            collection: "brand".to_owned(),
            name: "accent".to_owned(),
        })
    );

    let mut bad_token_alias = screen.clone();
    bad_token_alias
        .document
        .nodes
        .get_mut(&NodeId::new("home.board"))
        .expect("board")
        .variable_bindings
        .fields
        .insert("padding".to_owned(), "missing.space.md".to_owned());
    write_module(&fs, "screens/bad_sigil_free_tok.akdesign", &bad_token_alias);
    let g = load_project_graph(
        &fs,
        &parser,
        "screens/bad_sigil_free_tok.akdesign",
        ParseMode::Strict,
    )
    .expect("load bad sigil-free token");
    assert!(matches!(link_project(g), Err(DesignError::Link(_))));

    let mut bad_style_alias = screen;
    bad_style_alias
        .document
        .nodes
        .get_mut(&NodeId::new("home.label"))
        .expect("label")
        .style_refs
        .insert("text".to_owned(), "missing.heading".to_owned());
    write_module(
        &fs,
        "screens/bad_sigil_free_style.akdesign",
        &bad_style_alias,
    );
    let g = load_project_graph(
        &fs,
        &parser,
        "screens/bad_sigil_free_style.akdesign",
        ParseMode::Strict,
    )
    .expect("load bad sigil-free style");
    assert!(matches!(link_project(g), Err(DesignError::Link(_))));

    let bad_tok_mod = ParsedModule {
        kind: ModuleKind::Token,
        document: AkDesignDocument {
            collections: BTreeMap::from([(
                "broken".to_owned(),
                VariableCollection {
                    name: "broken".to_owned(),
                    default_mode: "light".to_owned(),
                    modes: vec![VariableMode {
                        id: "light".to_owned(),
                        name: "Light".to_owned(),
                    }],
                    variables: BTreeMap::from([(
                        "x".to_owned(),
                        VariableDef {
                            name: "x".to_owned(),
                            var_type: VariableType::Color,
                            values_by_mode: BTreeMap::from([(
                                "light".to_owned(),
                                VariableValue::Alias {
                                    collection: "ghost".to_owned(),
                                    name: "primary".to_owned(),
                                },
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
    };
    write_module(&fs, "tokens/broken.akdesign", &bad_tok_mod);
    let g = load_project_graph(&fs, &parser, "tokens/broken.akdesign", ParseMode::Strict)
        .expect("load broken token alias");
    assert!(matches!(link_project(g), Err(DesignError::Link(_))));
}

#[test]
fn dotted_collection_name_token_resolution() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"dotted-col-test\"\n")
        .expect("manifest");

    let mut collections = BTreeMap::new();
    collections.insert(
        "brand".to_owned(),
        VariableCollection {
            name: "brand".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "light".to_owned(),
                name: "Light".to_owned(),
            }],
            variables: BTreeMap::from([(
                "secondary".to_owned(),
                VariableDef {
                    name: "secondary".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "light".to_owned(),
                        VariableValue::Color(ColorRgba::new(0.2, 0.2, 0.2, 1.0)),
                    )]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );
    collections.insert(
        "brand.light".to_owned(),
        VariableCollection {
            name: "brand.light".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "light".to_owned(),
                name: "Light".to_owned(),
            }],
            variables: BTreeMap::from([(
                "primary".to_owned(),
                VariableDef {
                    name: "primary".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "light".to_owned(),
                        VariableValue::Color(ColorRgba::new(0.1, 0.5, 0.9, 1.0)),
                    )]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );
    let tokens_mod = ParsedModule {
        kind: ModuleKind::Token,
        document: AkDesignDocument {
            collections,
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "tokens/dotted.akdesign", &tokens_mod);

    let mut board = make_artboard("home.board", "Home");
    board.fills = vec![
        solid_paint(
            ColorRgba::new(0.1, 0.5, 0.9, 1.0),
            Some("t.brand.light.primary"),
        ),
        solid_paint(
            ColorRgba::new(0.1, 0.5, 0.9, 1.0),
            Some("$t.brand.light.primary"),
        ),
    ];
    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![UseDecl {
            module_path: "tokens/dotted.akdesign".to_owned(),
            alias: "t".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            nodes: BTreeMap::from([(board.id.clone(), board)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load dotted collection graph");
    let linked = link_project(graph).expect("link dotted collection project");
    let linked_board = linked
        .document
        .nodes
        .get(&NodeId::new("home.board"))
        .expect("board");
    match &linked_board.fills[0].kind {
        PaintKind::Solid { token_ref, .. } => {
            assert_eq!(token_ref.as_deref(), Some("brand.light.primary"));
        }
        other => panic!("expected solid paint, got {other:?}"),
    }
    match &linked_board.fills[1].kind {
        PaintKind::Solid { token_ref, .. } => {
            assert_eq!(token_ref.as_deref(), Some("brand.light.primary"));
        }
        other => panic!("expected solid paint, got {other:?}"),
    }
}

#[test]
fn parser_shaped_unknown_token_alias_is_rejected() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");

    fs.write_atomic(MANIFEST_FILE, b"name = \"parser-alias-test\"\n")
        .expect("manifest");

    let real_src = r#"tokens "semantic" {
  color fg = $ghost.primary
}
"#;
    let parsed_bad = akort_design::lang::parser::parse_source(
        real_src,
        Some("tokens/semantic.akdesign"),
        ParseMode::Strict,
    )
    .expect("parse real akdesign token source");
    assert_eq!(
        parsed_bad.document.collections["semantic"].variables["fg"]
            .values_by_mode
            .get("default"),
        Some(&VariableValue::Alias {
            collection: "semantic".to_owned(),
            name: "ghost.primary".to_owned(),
        })
    );

    fs.write_atomic("tokens/semantic.akdesign", real_src.as_bytes())
        .expect("write raw akdesign token source");
    let real_parser = akort_design::lang::AkDesignParser::new();
    let real_graph = load_project_graph(
        &fs,
        &real_parser,
        "tokens/semantic.akdesign",
        ParseMode::Strict,
    )
    .expect("load real token graph");
    assert!(matches!(
        link_project(real_graph),
        Err(DesignError::Link(_))
    ));

    let mock_parser = JsonMockParser;
    write_module(&fs, "tokens/ir_bad.akdesign", &parsed_bad);
    let ir_graph = load_project_graph(
        &fs,
        &mock_parser,
        "tokens/ir_bad.akdesign",
        ParseMode::Strict,
    )
    .expect("load ir bad token graph");
    assert!(matches!(link_project(ir_graph), Err(DesignError::Link(_))));

    let bare_unknown_src = r#"tokens "semantic" {
  color fg = $missing
}
"#;
    fs.write_atomic("tokens/bare_bad.akdesign", bare_unknown_src.as_bytes())
        .expect("write bare unknown token source");
    let bare_graph = load_project_graph(
        &fs,
        &real_parser,
        "tokens/bare_bad.akdesign",
        ParseMode::Strict,
    )
    .expect("load bare unknown token graph");
    assert!(matches!(
        link_project(bare_graph),
        Err(DesignError::Link(_))
    ));

    let valid_local_src = r#"tokens "semantic" {
  color base = #112233
  color fg = $base
}
"#;
    fs.write_atomic("tokens/local_ok.akdesign", valid_local_src.as_bytes())
        .expect("write valid local alias source");
    let local_graph = load_project_graph(
        &fs,
        &real_parser,
        "tokens/local_ok.akdesign",
        ParseMode::Strict,
    )
    .expect("load valid local alias graph");
    link_project(local_graph).expect("valid local alias must link");
}
