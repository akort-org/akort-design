#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::{DesignError, DesignResult, ParseDiagnostic};
use akort_design::fs::{DirEntryMeta, FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, ColorRgba, GradientStop, ImageScaleMode,
    ModuleKind, NodeId, NodeKind, NodeRecord, PageMeta, Paint, PaintKind, ParseMode, ParsedModule,
    PreservedFigData, SharedStyle, SharedStyleKind, SlotDecl, SlotFill, SourceId, SourceSpan,
    TextData, TextStyle, ThemeOverlay, Transform2D, UseDecl, VariableBindings, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue, ViewportSpec, WireGuid,
};
use akort_design::limits::{MAX_PROJECT_FILES, MAX_PROJECT_TOTAL_BYTES};
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, build_cache_key_for_project, compute_build_cache_key,
    link_project, load_manifest_or_fallback, load_project_graph, parse_manifest_toml, sha256_hex,
    single_file_sidecar_path, validate_rel_module_path,
};
use akort_design::traits::DesignParser;
use tempfile::TempDir;

struct JsonMockParser;

impl DesignParser for JsonMockParser {
    fn parse(&self, source: &str, _mode: ParseMode) -> DesignResult<ParsedModule> {
        serde_json::from_str(source.trim()).map_err(|err| {
            DesignError::Parse(Box::new(ParseDiagnostic {
                file: None,
                line: 1,
                col: 1,
                span: (0, source.len()),
                message: err.to_string(),
                hint: None,
            }))
        })
    }
}

struct MemoryFs {
    files: BTreeMap<String, Vec<u8>>,
}

impl MemoryFs {
    fn new(files: BTreeMap<String, Vec<u8>>) -> Self {
        Self { files }
    }
}

impl WorkspaceFs for MemoryFs {
    fn root_display(&self) -> String {
        "<memory>".to_owned()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        let Some(bytes) = self.files.get(rel_path) else {
            return Err(DesignError::NotFound(rel_path.to_owned()));
        };
        if bytes.len() > max_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes",
                actual: bytes.len() as u64,
                max: max_bytes as u64,
            });
        }
        Ok(bytes.clone())
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        let bytes = self.read_bytes(rel_path, max_bytes)?;
        String::from_utf8(bytes).map_err(|err| {
            DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
        })
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        if self.files.contains_key(rel_path) {
            return Ok(true);
        }
        let dir_prefix = format!("{rel_path}/");
        Ok(self.files.keys().any(|k| k.starts_with(&dir_prefix)))
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        let prefix = if rel_path.is_empty() || rel_path == "." {
            String::new()
        } else {
            format!("{rel_path}/")
        };
        let mut entries: BTreeMap<String, bool> = BTreeMap::new();
        for key in self.files.keys() {
            let Some(rest) = key.strip_prefix(&prefix) else {
                continue;
            };
            if let Some((dir, _)) = rest.split_once('/') {
                entries.insert(format!("{prefix}{dir}"), true);
            } else {
                entries.insert(key.clone(), false);
            }
        }
        Ok(entries
            .into_iter()
            .map(|(rel_path, is_dir)| DirEntryMeta { rel_path, is_dir })
            .collect())
    }

    fn write_atomic(&self, _rel_path: &str, _contents: &[u8]) -> DesignResult<()> {
        Err(DesignError::ReadOnlyViolation(
            "memory test fs is read-only".to_owned(),
        ))
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        let Some(bytes) = self.files.get(rel_path) else {
            return Err(DesignError::NotFound(rel_path.to_owned()));
        };
        Ok(FileDigest {
            len: bytes.len() as u64,
            mtime_nanos: 0,
            sha256: sha256_hex(bytes),
        })
    }
}

fn write_module(fs: &dyn WorkspaceFs, rel_path: &str, module: &ParsedModule) {
    let json = serde_json::to_vec_pretty(module).expect("serialize mock module");
    fs.write_atomic(rel_path, &json).expect("write mock module");
}

fn solid_paint(color: ColorRgba, token_ref: Option<&str>) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        kind: PaintKind::Solid {
            color,
            token_ref: token_ref.map(ToOwned::to_owned),
        },
        ..Default::default()
    }
}

fn make_node(id: &str, kind: NodeKind, name: &str) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: SourceId::new(id).ok(),
        kind,
        name: name.to_owned(),
        ..Default::default()
    }
}

fn make_artboard(id: &str, name: &str) -> NodeRecord {
    let mut node = make_node(id, NodeKind::Frame, name);
    node.is_artboard = true;
    node.width = 1440.0;
    node.height = 900.0;
    node
}

fn make_tokens_module() -> ParsedModule {
    let mut vars = BTreeMap::new();
    vars.insert(
        "primary".to_owned(),
        VariableDef {
            name: "primary".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "light".to_owned(),
                VariableValue::Color(ColorRgba::new(0.1, 0.3, 0.9, 1.0)),
            )]),
            description: None,
        },
    );
    vars.insert(
        "accent".to_owned(),
        VariableDef {
            name: "accent".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "light".to_owned(),
                VariableValue::Color(ColorRgba::new(0.9, 0.2, 0.4, 1.0)),
            )]),
            description: None,
        },
    );
    vars.insert(
        "ink".to_owned(),
        VariableDef {
            name: "ink".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "light".to_owned(),
                VariableValue::Color(ColorRgba::new(0.05, 0.05, 0.08, 1.0)),
            )]),
            description: None,
        },
    );
    vars.insert(
        "space.md".to_owned(),
        VariableDef {
            name: "space.md".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([("light".to_owned(), VariableValue::Float(16.0))]),
            description: None,
        },
    );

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
            variables: vars,
        },
    );

    let mut styles = BTreeMap::new();
    styles.insert(
        "heading".to_owned(),
        SharedStyle {
            name: "heading".to_owned(),
            kind: SharedStyleKind::Text,
            paints: Vec::new(),
            text_style: Some(TextStyle {
                font_size: 24.0,
                ..Default::default()
            }),
            effects: Vec::new(),
        },
    );

    ParsedModule {
        kind: ModuleKind::Token,
        document: AkDesignDocument {
            collections,
            styles,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn make_button_component_module() -> ParsedModule {
    let mut btn = make_node("button.root", NodeKind::Component, "Button");
    btn.wire_guid = Some(WireGuid::new(2, 10));
    btn.children = vec![NodeId::new("button.label")];
    btn.fills = vec![solid_paint(
        ColorRgba::new(0.1, 0.3, 0.9, 1.0),
        Some("$t.primary"),
    )];

    let mut label = make_node("button.label", NodeKind::Text, "Label");
    label.parent = Some(NodeId::new("button.root"));
    label.wire_guid = Some(WireGuid::new(2, 11));
    label.text = Some(TextData {
        content: "Submit".to_owned(),
        default_style: TextStyle {
            color: Some(ColorRgba::new(0.05, 0.05, 0.08, 1.0)),
            color_token: Some("$t.ink".to_owned()),
            ..Default::default()
        },
        ..Default::default()
    });

    let mut nodes = BTreeMap::new();
    nodes.insert(btn.id.clone(), btn);
    nodes.insert(label.id.clone(), label);

    let mut spans = BTreeMap::new();
    spans.insert(
        NodeId::new("button.root"),
        SourceSpan {
            file: "components/button.akdesign".to_owned(),
            start_byte: 0,
            end_byte: 40,
            line: 2,
            col: 1,
        },
    );

    ParsedModule {
        kind: ModuleKind::Component,
        uses: vec![UseDecl {
            module_path: "tokens/base.akdesign".to_owned(),
            alias: "t".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            nodes,
            ..Default::default()
        },
        spans,
        ..Default::default()
    }
}

fn make_card_component_module() -> ParsedModule {
    let mut card = make_node("card.root", NodeKind::Component, "Card");
    card.wire_guid = Some(WireGuid::new(3, 20));
    card.children = vec![
        NodeId::new("card.cta"),
        NodeId::new("card.default-header"),
        NodeId::new("card.default-body"),
    ];

    let mut cta = make_node("card.cta", NodeKind::Instance, "CTA");
    cta.parent = Some(NodeId::new("card.root"));
    cta.component_id = Some(NodeId::new("btn::Button"));

    let mut default_header = make_node("card.default-header", NodeKind::Text, "Default Header");
    default_header.parent = Some(NodeId::new("card.root"));
    default_header.text = Some(TextData {
        content: "Default Header".to_owned(),
        ..Default::default()
    });

    let mut default_body = make_node("card.default-body", NodeKind::Text, "Default Body");
    default_body.parent = Some(NodeId::new("card.root"));
    default_body.text = Some(TextData {
        content: "Default Body".to_owned(),
        ..Default::default()
    });

    let mut nodes = BTreeMap::new();
    nodes.insert(card.id.clone(), card);
    nodes.insert(cta.id.clone(), cta);
    nodes.insert(default_header.id.clone(), default_header);
    nodes.insert(default_body.id.clone(), default_body);

    let mut slots = BTreeMap::new();
    slots.insert(
        NodeId::new("card.root"),
        vec![
            SlotDecl {
                name: "header".to_owned(),
                default_children: vec![NodeId::new("card.default-header")],
            },
            SlotDecl {
                name: "body".to_owned(),
                default_children: vec![NodeId::new("card.default-body")],
            },
        ],
    );

    ParsedModule {
        kind: ModuleKind::Component,
        uses: vec![
            UseDecl {
                module_path: "tokens/base.akdesign".to_owned(),
                alias: "t".to_owned(),
                span: None,
            },
            UseDecl {
                module_path: "components/button.akdesign".to_owned(),
                alias: "btn".to_owned(),
                span: None,
            },
        ],
        slots,
        document: AkDesignDocument {
            nodes,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn setup_valid_split_project(dir: &TempDir) -> JailedFs {
    let fs = JailedFs::new(dir.path()).expect("init jailed fs");
    let manifest_toml = r#"
name = "demo-app"
default_mode = "light"

[rules]
strict_ids = true
max_artboards_per_screen = 1
require_tokens = false
max_matrix = 8
"#;
    fs.write_atomic(MANIFEST_FILE, manifest_toml.as_bytes())
        .expect("write manifest");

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

    let mut artboard = make_artboard("home.artboard", "Home");
    artboard.children = vec![
        NodeId::new("home.card-inst"),
        NodeId::new("home.hero-image"),
    ];
    artboard.fills = vec![solid_paint(
        ColorRgba::new(0.1, 0.3, 0.9, 1.0),
        Some("$t.primary"),
    )];

    let mut card_inst = make_node("home.card-inst", NodeKind::Instance, "Hero Card");
    card_inst.parent = Some(NodeId::new("home.artboard"));
    card_inst.component_id = Some(NodeId::new("card.Card"));
    card_inst.style_refs = BTreeMap::from([("text".to_owned(), "@t.heading".to_owned())]);
    card_inst.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("gap".to_owned(), "$t.space.md".to_owned())]),
    };

    let mut hero_img = make_node("home.hero-image", NodeKind::Image, "Hero Banner");
    hero_img.parent = Some(NodeId::new("home.artboard"));
    hero_img.image_asset = Some("assets/hero.png".to_owned());

    let mut screen_nodes = BTreeMap::new();
    screen_nodes.insert(artboard.id.clone(), artboard);
    screen_nodes.insert(card_inst.id.clone(), card_inst);
    screen_nodes.insert(hero_img.id.clone(), hero_img);

    let mut code_connect = BTreeMap::new();
    code_connect.insert(
        "home.artboard".to_owned(),
        CodeConnectEntry {
            node_id: "home.artboard".to_owned(),
            source: "src/Home.tsx".to_owned(),
            component_name: "HomeScreen".to_owned(),
            label: CodeConnectLabel::React,
            prop_map: BTreeMap::new(),
        },
    );

    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        uses: vec![
            UseDecl {
                module_path: "tokens/base.akdesign".to_owned(),
                alias: "t".to_owned(),
                span: None,
            },
            UseDecl {
                module_path: "components/card.akdesign".to_owned(),
                alias: "card".to_owned(),
                span: None,
            },
        ],
        document: AkDesignDocument {
            nodes: screen_nodes,
            code_connect,
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let mut section = make_node("overview.section", NodeKind::Section, "Flow Overview");
    section.width = 1800.0;
    section.height = 1200.0;
    let page = ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![UseDecl {
            module_path: "screens/home.akdesign".to_owned(),
            alias: "home".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page.overview"),
                name: "Overview".to_owned(),
                background: None,
                root_children: vec![NodeId::new("overview.section")],
            }],
            nodes: BTreeMap::from([(section.id.clone(), section)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "pages/overview.akdesign", &page);

    let preserved = PreservedFigData {
        container_version: 21,
        schema_blob: vec![1, 2, 3, 4],
        source_to_wire: BTreeMap::from([(NodeId::new("button.root"), WireGuid::new(2, 10))]),
        ..Default::default()
    };
    let preserved_bytes = serde_json::to_vec(&preserved).expect("serialize preserved");
    fs.write_atomic(PRESERVATION_SIDECAR_PATH, &preserved_bytes)
        .expect("write preservation sidecar");

    fs.write_atomic("assets/hero.png", b"\x89PNG\r\n\x1a\nfake-hero-bytes")
        .expect("write hero asset");

    fs
}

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
fn single_file_fallback_loads_sidecar_and_invalidates_cache_key() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    let entry = "solo/landing.akdesign";
    assert_eq!(
        single_file_sidecar_path(entry),
        "solo/landing.akdesign.fig-envelope.json"
    );

    let loaded_manifest = load_manifest_or_fallback(&fs, entry).expect("fallback manifest");
    assert!(loaded_manifest.is_single_file);
    assert_eq!(loaded_manifest.manifest.name, "landing");
    assert!(loaded_manifest.manifest_path.is_none());

    let single_mod = ParsedModule {
        kind: ModuleKind::SingleFile,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(
                NodeId::new("solo.board"),
                make_artboard("solo.board", "Landing"),
            )]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, entry, &single_mod);

    let sidecar_v1 = PreservedFigData {
        container_version: 18,
        schema_blob: vec![9, 8, 7],
        ..Default::default()
    };
    fs.write_atomic(
        &single_file_sidecar_path(entry),
        &serde_json::to_vec(&sidecar_v1).expect("serialize v1"),
    )
    .expect("write sidecar v1");

    let graph1 =
        load_project_graph(&fs, &parser, entry, ParseMode::Strict).expect("load single-file");
    assert!(graph1.manifest.is_single_file);
    assert!(
        graph1
            .sidecar_digests
            .contains_key("solo/landing.akdesign.fig-envelope.json")
    );
    let linked1 = link_project(graph1).expect("link single-file");
    assert_eq!(
        linked1
            .document
            .preserved
            .as_ref()
            .expect("preserved v1")
            .container_version,
        18
    );
    let key1 = build_cache_key_for_project(&linked1, "0.1.0", "v1", None, None, None);

    let sidecar_v2 = PreservedFigData {
        container_version: 19,
        schema_blob: vec![9, 8, 7, 6],
        ..Default::default()
    };
    fs.write_atomic(
        &single_file_sidecar_path(entry),
        &serde_json::to_vec(&sidecar_v2).expect("serialize v2"),
    )
    .expect("write sidecar v2");

    let graph2 =
        load_project_graph(&fs, &parser, entry, ParseMode::Strict).expect("reload single-file");
    let linked2 = link_project(graph2).expect("relink single-file");
    let key2 = build_cache_key_for_project(&linked2, "0.1.0", "v1", None, None, None);
    assert_ne!(key1, key2);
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
    assert_eq!(linked_inst.children.len(), 2);

    // Unfilled "header" slot keeps cloned default child; filled "body" slot uses custom_body.
    let header_child = linked
        .document
        .nodes
        .get(&linked_inst.children[0])
        .expect("unfilled header child");
    assert_eq!(header_child.slot_name.as_deref(), Some("header"));
    assert_eq!(header_child.parent, Some(NodeId::new("home.card")));
    assert_eq!(
        header_child.text.as_ref().map(|t| t.content.as_str()),
        Some("Default Header")
    );

    assert_eq!(linked_inst.children[1], NodeId::new("home.custom-body"));
    let body_child = linked
        .document
        .nodes
        .get(&NodeId::new("home.custom-body"))
        .expect("filled body child");
    assert_eq!(body_child.slot_name.as_deref(), Some("body"));
    assert_eq!(body_child.parent, Some(NodeId::new("home.card")));
    assert!(
        !linked_inst
            .children
            .iter()
            .any(|id| id.as_str().contains("default-body")),
        "filled slot must replace default child"
    );

    // Component definition itself remains intact with its defaults.
    let comp_def = linked
        .document
        .nodes
        .get(&NodeId::new("card.root"))
        .expect("card component");
    assert!(
        comp_def
            .children
            .contains(&NodeId::new("card.default-body"))
    );

    // Filling an unknown slot fails with DesignError::Link.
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
                (board.id.clone(), board),
                (inst.id.clone(), inst),
                (custom_body.id.clone(), custom_body),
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
}

#[test]
fn transitive_cache_key_invalidation_and_determinism() {
    let dir = TempDir::new().expect("temp dir");
    let fs = setup_valid_split_project(&dir);
    let parser = JsonMockParser;

    let link_home = |fs: &JailedFs| {
        let g = load_project_graph(fs, &parser, "screens/home.akdesign", ParseMode::Strict)
            .expect("load graph");
        link_project(g).expect("link")
    };

    let base_linked = link_home(&fs);
    let base_key = build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, None);
    let repeat_key = build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, None);
    assert_eq!(base_key, repeat_key);
    assert_eq!(base_key.len(), 64);

    // Negative zero normalizes to positive zero in build cache key.
    let vp_pos = ViewportSpec {
        name: Some("desktop".to_owned()),
        width: 1440,
        height: 900,
        scale: 0.0,
    };
    let vp_neg = ViewportSpec {
        scale: -0.0,
        ..vp_pos.clone()
    };
    let key_pos_zero =
        build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, Some(&vp_pos));
    let key_neg_zero =
        build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, Some(&vp_neg));
    assert_eq!(key_pos_zero, key_neg_zero);

    let mut distinct_keys: BTreeSet<String> = BTreeSet::from([base_key]);

    // 1. --set token override
    let set_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "brand.primary".to_owned(),
            VariableValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
        )]),
        ..Default::default()
    };
    assert!(distinct_keys.insert(build_cache_key_for_project(
        &base_linked,
        "0.1.0",
        "v1",
        Some(&set_overlay),
        None,
        None,
    )));

    // 2. --theme overlay
    let theme_overlay = ThemeOverlay {
        theme_file: Some("themes/dark.akdesign".to_owned()),
        ..Default::default()
    };
    assert!(distinct_keys.insert(build_cache_key_for_project(
        &base_linked,
        "0.1.0",
        "v1",
        Some(&theme_overlay),
        Some("deadbeef"),
        None,
    )));

    // 3. active mode
    let mode_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("brand".to_owned(), "dark".to_owned())]),
        ..Default::default()
    };
    assert!(distinct_keys.insert(build_cache_key_for_project(
        &base_linked,
        "0.1.0",
        "v1",
        Some(&mode_overlay),
        None,
        None,
    )));

    // 4. viewport
    let vp = ViewportSpec {
        name: Some("mobile".to_owned()),
        width: 390,
        height: 844,
        scale: 2.0,
    };
    assert!(distinct_keys.insert(build_cache_key_for_project(
        &base_linked,
        "0.1.0",
        "v1",
        None,
        None,
        Some(&vp),
    )));

    // 5. Mutate imported token file
    let mut mutated_tokens = make_tokens_module();
    mutated_tokens
        .document
        .collections
        .get_mut("brand")
        .expect("brand")
        .variables
        .get_mut("space.md")
        .expect("space.md")
        .values_by_mode
        .insert("light".to_owned(), VariableValue::Float(20.0));
    write_module(&fs, "tokens/base.akdesign", &mutated_tokens);
    let key_tok = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None);
    assert!(distinct_keys.insert(key_tok));

    // 6. Mutate transitively imported component file
    let mut mutated_btn = make_button_component_module();
    mutated_btn
        .document
        .nodes
        .get_mut(&NodeId::new("button.label"))
        .expect("label")
        .text
        .as_mut()
        .expect("text")
        .content = "Continue".to_owned();
    write_module(&fs, "components/button.akdesign", &mutated_btn);
    let key_comp = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None);
    assert!(distinct_keys.insert(key_comp));

    // 7. Mutate preservation sidecar
    let mutated_sidecar = PreservedFigData {
        container_version: 22,
        schema_blob: vec![5, 6, 7],
        ..Default::default()
    };
    fs.write_atomic(
        PRESERVATION_SIDECAR_PATH,
        &serde_json::to_vec(&mutated_sidecar).expect("serialize sidecar"),
    )
    .expect("write sidecar");
    let key_sidecar = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None);
    assert!(distinct_keys.insert(key_sidecar));

    // 8. Mutate referenced asset
    fs.write_atomic("assets/hero.png", b"\x89PNG\r\n\x1a\nmutated-hero-bytes")
        .expect("mutate asset");
    let key_asset = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None);
    assert!(distinct_keys.insert(key_asset));

    // 9. Image fill PaintKind::Image asset_hash discovery in cache key
    let mut img_board = make_artboard("home.artboard", "Home");
    img_board.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        kind: PaintKind::Image {
            asset_hash: "bg_hash_01".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
        },
        ..Default::default()
    }];
    let img_screen = ParsedModule {
        kind: ModuleKind::Screen,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(img_board.id.clone(), img_board)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/img.akdesign", &img_screen);
    fs.write_atomic("assets/bg_hash_01.png", b"img-v1")
        .expect("write hash asset v1");
    let g_img1 = load_project_graph(&fs, &parser, "screens/img.akdesign", ParseMode::Strict)
        .expect("load img screen v1");
    assert!(g_img1.asset_digests.contains_key("assets/bg_hash_01.png"));
    let k_img1 = build_cache_key_for_project(
        &link_project(g_img1).expect("link img v1"),
        "0.1.0",
        "v1",
        None,
        None,
        None,
    );
    fs.write_atomic("assets/bg_hash_01.png", b"img-v2")
        .expect("write hash asset v2");
    let g_img2 = load_project_graph(&fs, &parser, "screens/img.akdesign", ParseMode::Strict)
        .expect("load img screen v2");
    let k_img2 = build_cache_key_for_project(
        &link_project(g_img2).expect("link img v2"),
        "0.1.0",
        "v1",
        None,
        None,
        None,
    );
    assert_ne!(k_img1, k_img2);

    // Direct compute_build_cache_key check for length-prefix boundary safety
    let mut input_a = akort_design::linker::BuildCacheKeyInput {
        compiler_version: "ab".to_owned(),
        schema_version: "c".to_owned(),
        ..Default::default()
    };
    let input_b = akort_design::linker::BuildCacheKeyInput {
        compiler_version: "a".to_owned(),
        schema_version: "bc".to_owned(),
        ..Default::default()
    };
    assert_ne!(
        compute_build_cache_key(&input_a),
        compute_build_cache_key(&input_b)
    );
    input_a.compiler_version = "a".to_owned();
    input_a.schema_version = "bc".to_owned();
    assert_eq!(
        compute_build_cache_key(&input_a),
        compute_build_cache_key(&input_b)
    );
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
