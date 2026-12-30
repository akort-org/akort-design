use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult, ParseDiagnostic};
use akort_design::fs::{DirEntryMeta, FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, ColorRgba, ModuleKind, NodeId, NodeKind,
    NodeRecord, PageMeta, Paint, PaintKind, ParseMode, ParsedModule, PreservedFigData, SharedStyle,
    SharedStyleKind, SlotDecl, SourceId, SourceSpan, TextData, TextStyle, UseDecl,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
    WireGuid,
};
use akort_design::linker::{MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, sha256_hex};
use akort_design::traits::DesignParser;
use tempfile::TempDir;

pub(crate) struct JsonMockParser;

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

pub(crate) struct MemoryFs {
    files: BTreeMap<String, Vec<u8>>,
}

impl MemoryFs {
    pub(crate) fn new(files: BTreeMap<String, Vec<u8>>) -> Self {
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

pub(crate) fn write_module(fs: &dyn WorkspaceFs, rel_path: &str, module: &ParsedModule) {
    let json = serde_json::to_vec_pretty(module).expect("serialize mock module");
    fs.write_atomic(rel_path, &json).expect("write mock module");
}

pub(crate) fn solid_paint(color: ColorRgba, token_ref: Option<&str>) -> Paint {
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

pub(crate) fn make_node(id: &str, kind: NodeKind, name: &str) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: SourceId::new(id).ok(),
        kind,
        name: name.to_owned(),
        ..Default::default()
    }
}

pub(crate) fn make_artboard(id: &str, name: &str) -> NodeRecord {
    let mut node = make_node(id, NodeKind::Frame, name);
    node.is_artboard = true;
    node.width = 1440.0;
    node.height = 900.0;
    node
}

pub(crate) fn make_tokens_module() -> ParsedModule {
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
            semantic: None,
            usage: None,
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
            semantic: None,
            usage: None,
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
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "space.md".to_owned(),
        VariableDef {
            name: "space.md".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([("light".to_owned(), VariableValue::Float(16.0))]),
            description: None,
            semantic: None,
            usage: None,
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
            documentation: None,
            guides: Vec::new(),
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

pub(crate) fn make_button_component_module() -> ParsedModule {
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

pub(crate) fn make_card_component_module() -> ParsedModule {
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

pub(crate) fn setup_valid_split_project(dir: &TempDir) -> JailedFs {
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
                background_token: None,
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
