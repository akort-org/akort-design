use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, ColorRgba, DocumentColorProfile, NodeId,
    NodeKind, NodeRecord, PageMeta, Paint, PaintKind, PluginDataRecord, RawBlobRef, SharedStyle,
    SharedStyleKind, SourceId, TextData, TextStyle, VariableBindings, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::vcs::validate_document_invariants;

pub(crate) fn solid_paint(hex: &str, token_ref: Option<&str>) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::from_hex(hex).expect("valid hex color"),
            token_ref: token_ref.map(str::to_owned),
        },
        ..Paint::default()
    }
}

pub(crate) fn make_node(
    id: &str,
    source_id: Option<&str>,
    kind: NodeKind,
    name: &str,
    parent: Option<&str>,
    width: f32,
    height: f32,
) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: source_id.map(|s| SourceId::new(s).expect("valid source id")),
        parent: parent.map(NodeId::new),
        kind,
        name: name.to_owned(),
        width,
        height,
        ..NodeRecord::default()
    }
}

pub(crate) fn plugin_rec(plugin_id: &str, key: &str, value: &str) -> PluginDataRecord {
    PluginDataRecord {
        plugin_id: plugin_id.to_owned(),
        key: key.to_owned(),
        value: value.to_owned(),
    }
}

pub(crate) fn raw_blob(index: u32, sha256: &str, bytes_b64: &str) -> RawBlobRef {
    RawBlobRef {
        index,
        sha256: sha256.to_owned(),
        bytes_b64: bytes_b64.to_owned(),
    }
}

pub(crate) fn sample_base_document() -> AkDesignDocument {
    let mut theme_vars = BTreeMap::new();
    theme_vars.insert(
        "bg.surface".to_owned(),
        VariableDef {
            name: "bg.surface".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([
                (
                    "dark".to_owned(),
                    VariableValue::Color(ColorRgba::from_hex("#0f1115").expect("hex")),
                ),
                (
                    "light".to_owned(),
                    VariableValue::Color(ColorRgba::from_hex("#ffffff").expect("hex")),
                ),
            ]),
            description: Some("Surface background".to_owned()),
            semantic: None,
            usage: None,
        },
    );
    theme_vars.insert(
        "text.primary".to_owned(),
        VariableDef {
            name: "text.primary".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "dark".to_owned(),
                VariableValue::Color(ColorRgba::from_hex("#f3f4f6").expect("hex")),
            )]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    theme_vars.insert(
        "space.md".to_owned(),
        VariableDef {
            name: "space.md".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([("dark".to_owned(), VariableValue::Float(16.0))]),
            description: None,
            semantic: None,
            usage: None,
        },
    );

    let mut collections = BTreeMap::new();
    collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "dark".to_owned(),
            modes: vec![
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
            ],
            variables: theme_vars,
        },
    );

    let mut styles = BTreeMap::new();
    styles.insert(
        "CardFill".to_owned(),
        SharedStyle {
            name: "CardFill".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![solid_paint("#161a22", Some("$Theme.bg.surface"))],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );

    let mut code_connect = BTreeMap::new();
    code_connect.insert(
        "header".to_owned(),
        CodeConnectEntry {
            node_id: "header".to_owned(),
            source: "src/views/header.rs".to_owned(),
            component_name: "DashboardHeader".to_owned(),
            label: CodeConnectLabel::Gpui,
            prop_map: BTreeMap::from([("title".to_owned(), "headerTitle".to_owned())]),
        },
    );

    let mut artboard = make_node(
        "dashboard",
        Some("dashboard"),
        NodeKind::Frame,
        "Dashboard",
        None,
        1440.0,
        900.0,
    );
    artboard.is_artboard = true;
    artboard.order_key = "a0".to_owned();
    artboard.fills = vec![solid_paint("#0f1115", Some("$bg.surface"))];
    artboard.children = vec![NodeId::new("header"), NodeId::new("body")];

    let mut header = make_node(
        "header",
        Some("dashboard.header"),
        NodeKind::Frame,
        "Header",
        Some("dashboard"),
        1440.0,
        64.0,
    );
    header.order_key = "a0".to_owned();
    header.children = vec![NodeId::new("title")];

    let mut title = make_node(
        "title",
        Some("dashboard.header.title"),
        NodeKind::Text,
        "Title",
        Some("header"),
        200.0,
        24.0,
    );
    title.order_key = "a0".to_owned();
    title.text = Some(TextData {
        content: "Akort".to_owned(),
        default_style: TextStyle {
            color_token: Some("$Theme.text.primary".to_owned()),
            ..TextStyle::default()
        },
        ..TextData::default()
    });

    let mut body = make_node(
        "body",
        Some("dashboard.body"),
        NodeKind::Frame,
        "Body",
        Some("dashboard"),
        1440.0,
        836.0,
    );
    body.order_key = "a1".to_owned();
    body.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("gap".to_owned(), "$Theme.space.md".to_owned())]),
    };

    let mut nodes = BTreeMap::new();
    nodes.insert(artboard.id.clone(), artboard);
    nodes.insert(header.id.clone(), header);
    nodes.insert(title.id.clone(), title);
    nodes.insert(body.id.clone(), body);

    let doc = AkDesignDocument {
        name: "Akort Dashboard".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: Some(ColorRgba::from_hex("#0f1115").expect("hex")),
            background_token: None,
            root_children: vec![NodeId::new("dashboard")],
        }],
        nodes,
        collections,
        styles,
        code_connect,
        preserved: None,
        provenance: None,
    };
    validate_document_invariants(&doc).expect("base fixture must satisfy all invariants");
    doc
}
