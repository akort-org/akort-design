use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, ColorRgba, Effect, EffectKind, NodeId, NodeKind,
    NodeRecord, PageMeta, Paint, PaintKind, SharedStyle, SharedStyleKind, SourceId,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, WireStoreReader, build_compact_wire_store, decode_binary_schema,
    decode_fig_container, decode_message, decode_message_exact, encode_message_strict,
    read_zip_archive, try_default_fig_schema,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::split_io::populate_baseline_digests;
use akort_design::traits::FigCompiler;

use crate::common::KITCHEN_SINK_FIG_BYTES;

fn decode_fig_node_changes(fig_bytes: &[u8]) -> BTreeMap<(u32, u32), Vec<KiwiValue>> {
    let zip = read_zip_archive(fig_bytes).expect("read fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    let mut by_guid: BTreeMap<(u32, u32), Vec<KiwiValue>> = BTreeMap::new();
    for nc in msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges")
    {
        let g = nc.field("guid").expect("guid");
        let key = (
            g.field("sessionID")
                .and_then(KiwiValue::as_u32)
                .expect("sid"),
            g.field("localID").and_then(KiwiValue::as_u32).expect("lid"),
        );
        by_guid.entry(key).or_default().push(nc.clone());
    }
    by_guid
}

pub(crate) fn add_comprehensive_doc_variables_and_styles(doc: &mut AkDesignDocument) {
    // Variable collection with 2 modes and all 4 types + alias
    let mut vars = BTreeMap::new();
    vars.insert(
        "brand".to_owned(),
        VariableDef {
            name: "brand".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([
                (
                    "dark".to_owned(),
                    VariableValue::Color(ColorRgba::new(0.2, 0.5, 1.0, 1.0)),
                ),
                (
                    "light".to_owned(),
                    VariableValue::Color(ColorRgba::new(0.1, 0.3, 0.9, 1.0)),
                ),
            ]),
            description: Some("Brand primary color".to_owned()),
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "brand_alias".to_owned(),
        VariableDef {
            name: "brand_alias".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([
                (
                    "dark".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "brand".to_owned(),
                    },
                ),
                (
                    "light".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "brand".to_owned(),
                    },
                ),
            ]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "radius_md".to_owned(),
        VariableDef {
            name: "radius_md".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([
                ("dark".to_owned(), VariableValue::Float(12.0)),
                ("light".to_owned(), VariableValue::Float(8.0)),
            ]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "label_text".to_owned(),
        VariableDef {
            name: "label_text".to_owned(),
            var_type: VariableType::String,
            values_by_mode: BTreeMap::from([
                (
                    "dark".to_owned(),
                    VariableValue::String("Dark Label".to_owned()),
                ),
                (
                    "light".to_owned(),
                    VariableValue::String("Light Label".to_owned()),
                ),
            ]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "show_badge".to_owned(),
        VariableDef {
            name: "show_badge".to_owned(),
            var_type: VariableType::Boolean,
            values_by_mode: BTreeMap::from([
                ("dark".to_owned(), VariableValue::Boolean(true)),
                ("light".to_owned(), VariableValue::Boolean(false)),
            ]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "dark".to_owned(),
            modes: vec![
                VariableMode {
                    id: "dark".to_owned(),
                    name: "dark".to_owned(),
                },
                VariableMode {
                    id: "light".to_owned(),
                    name: "light".to_owned(),
                },
            ],
            variables: vars,
        },
    );

    // Shared styles
    doc.styles.insert(
        "SurfaceFill".to_owned(),
        SharedStyle {
            name: "SurfaceFill".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.1, 0.12, 0.16, 1.0),
                    token_ref: Some("Theme/brand".to_owned()),
                },
            }],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );
    doc.styles.insert(
        "Elevation1".to_owned(),
        SharedStyle {
            name: "Elevation1".to_owned(),
            kind: SharedStyleKind::Effect,
            paints: Vec::new(),
            text_style: None,
            effects: vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::DropShadow {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 0.25),
                    offset_x: 0.0,
                    offset_y: 4.0,
                    radius: 12.0,
                    spread: 0.0,
                    show_shadow_behind_node: false,
                },
                color_token: None,
            }],
            documentation: None,
            guides: Vec::new(),
        },
    );
}

#[test]
fn linked_collection_dot_token_bindings_and_edited_default_mode_roundtrip() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-vars");
    let card_a_id = NodeId::new("card.dot");
    let card_b_id = NodeId::new("card.bare");

    let mut doc = AkDesignDocument {
        name: "Token Bindings".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![card_a_id.clone(), card_b_id.clone()],
        }],
        ..Default::default()
    };

    let mut vars = BTreeMap::new();
    vars.insert(
        "accent".to_owned(),
        VariableDef {
            name: "accent".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([
                (
                    "light".to_owned(),
                    VariableValue::Color(ColorRgba::new(0.2, 0.4, 0.9, 1.0)),
                ),
                (
                    "dark".to_owned(),
                    VariableValue::Color(ColorRgba::new(0.5, 0.7, 1.0, 1.0)),
                ),
            ]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "radius_lg".to_owned(),
        VariableDef {
            name: "radius_lg".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([
                ("light".to_owned(), VariableValue::Float(16.0)),
                ("dark".to_owned(), VariableValue::Float(12.0)),
            ]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    vars.insert(
        "spacing_sm".to_owned(),
        VariableDef {
            name: "spacing_sm".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([
                ("light".to_owned(), VariableValue::Float(8.0)),
                ("dark".to_owned(), VariableValue::Float(6.0)),
            ]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![
                VariableMode {
                    id: "light".to_owned(),
                    name: "light".to_owned(),
                },
                VariableMode {
                    id: "dark".to_owned(),
                    name: "dark".to_owned(),
                },
            ],
            variables: vars,
        },
    );

    doc.nodes.insert(
        card_a_id.clone(),
        NodeRecord {
            id: card_a_id.clone(),
            source_id: Some(SourceId::new("card.dot").expect("sid")),
            parent: Some(page_id.clone()),
            kind: NodeKind::Frame,
            name: "DotCard".to_owned(),
            width: 100.0,
            height: 100.0,
            fills: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.2, 0.4, 0.9, 1.0),
                    token_ref: Some("Theme.accent".to_owned()),
                },
            }],
            variable_bindings: VariableBindings {
                fields: BTreeMap::from([
                    ("corner_radius".to_owned(), "$Theme.radius_lg".to_owned()),
                    ("gap".to_owned(), "Theme/spacing_sm".to_owned()),
                ]),
            },
            ..Default::default()
        },
    );
    doc.nodes.insert(
        card_b_id.clone(),
        NodeRecord {
            id: card_b_id.clone(),
            source_id: Some(SourceId::new("card.bare").expect("sid")),
            parent: Some(page_id),
            kind: NodeKind::Rectangle,
            name: "BareCard".to_owned(),
            width: 80.0,
            height: 80.0,
            fills: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.2, 0.4, 0.9, 1.0),
                    token_ref: Some("accent".to_owned()),
                },
            }],
            variable_bindings: VariableBindings {
                fields: BTreeMap::from([("corner_radius".to_owned(), "radius_lg".to_owned())]),
            },
            ..Default::default()
        },
    );

    let fig1 = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile token bindings");
    let (mut rt1, _) = compiler.import_fig(&fig1).expect("import token bindings");

    let rt_a = &rt1.nodes[&card_a_id];
    assert!(matches!(
        &rt_a.fills[0].kind,
        PaintKind::Solid { token_ref: Some(t), .. } if t == "Theme/accent"
    ));
    assert_eq!(
        rt_a.variable_bindings
            .fields
            .get("corner_radius")
            .map(String::as_str),
        Some("Theme/radius_lg")
    );
    assert_eq!(
        rt_a.variable_bindings.fields.get("gap").map(String::as_str),
        Some("Theme/spacing_sm")
    );

    let rt_b = &rt1.nodes[&card_b_id];
    assert!(matches!(
        &rt_b.fills[0].kind,
        PaintKind::Solid { token_ref: Some(t), .. } if t == "Theme/accent"
    ));
    assert_eq!(
        rt_b.variable_bindings
            .fields
            .get("corner_radius")
            .map(String::as_str),
        Some("Theme/radius_lg")
    );

    // Edit default_mode from "light" -> "dark" while preserved.mode_order still has ["light", "dark"].
    assert_eq!(
        rt1.preserved.as_ref().expect("preserved").mode_order["Theme"],
        vec!["light".to_owned(), "dark".to_owned()]
    );
    rt1.collections
        .get_mut("Theme")
        .expect("Theme")
        .default_mode = "dark".to_owned();

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("compile after editing default_mode");
    let (rt2, _) = compiler
        .import_fig(&fig2)
        .expect("reimport edited default_mode");
    let rt_col = &rt2.collections["Theme"];
    assert_eq!(rt_col.default_mode, "dark");
    assert_eq!(rt_col.modes[0].id, "dark");
    assert_eq!(rt_col.modes[1].id, "light");
}

#[test]
fn sync_back_overwritten_baseline_digests_do_not_mask_edits() {
    let compiler = KiwiFigCompiler::new();
    let (mut doc, assets) = compiler
        .import_fig(KITCHEN_SINK_FIG_BYTES)
        .expect("import kitchen_sink");

    let target_id = doc
        .nodes
        .values()
        .find(|n| n.kind == NodeKind::Rectangle && !n.fills.is_empty())
        .expect("rectangle node")
        .id
        .clone();
    let target_col_name = doc
        .collections
        .iter()
        .find(|(_, c)| c.modes.len() >= 2)
        .map(|(k, _)| k.clone())
        .expect("multi-mode collection");
    let new_default_mode = doc.collections[&target_col_name].modes[1].id.clone();

    // Edit node properties and collection default_mode.
    {
        let n = doc.nodes.get_mut(&target_id).expect("target node");
        n.name = "EditedAfterSyncBack".to_owned();
        n.width = 321.0;
        n.fills = vec![Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.12, 0.34, 0.56, 1.0),
                token_ref: None,
            },
        }];
    }
    doc.collections
        .get_mut(&target_col_name)
        .expect("col")
        .default_mode = new_default_mode.clone();

    // Simulate sync_back overwriting baseline_*_digests with the edited IR while keeping old wire_store.
    let mut preserved = doc.preserved.take().expect("preserved");
    populate_baseline_digests(&mut preserved, &doc);
    doc.preserved = Some(preserved);

    let compiled = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile after sync_back baseline overwrite");
    let (rt, _) = compiler.import_fig(&compiled).expect("reimport");

    let rt_node = rt
        .nodes
        .values()
        .find(|n| n.name == "EditedAfterSyncBack")
        .expect("edited node name must survive sync_back baseline overwrite");
    assert!((rt_node.width - 321.0).abs() < 1e-3);
    assert!(matches!(
        &rt_node.fills[0].kind,
        PaintKind::Solid { color, .. }
            if (color.r - 0.12).abs() < 1e-3
                && (color.g - 0.34).abs() < 1e-3
                && (color.b - 0.56).abs() < 1e-3
    ));
    assert_eq!(
        rt.collections[&target_col_name].default_mode,
        new_default_mode
    );
}

#[test]
fn moving_node_across_pages_reordering_siblings_and_dot_token_normalization() {
    let compiler = KiwiFigCompiler::new();
    let page1_id = NodeId::new("page-1");
    let page2_id = NodeId::new("page-2");
    let a_id = NodeId::new("node.a");
    let b_id = NodeId::new("node.b");
    let c_id = NodeId::new("node.c");

    let mut doc = AkDesignDocument {
        name: "Reorder And Move".to_owned(),
        version: 1,
        pages: vec![
            PageMeta {
                id: page1_id.clone(),
                name: "Page 1".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![a_id.clone(), b_id.clone(), c_id.clone()],
            },
            PageMeta {
                id: page2_id.clone(),
                name: "Page 2".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            },
        ],
        ..Default::default()
    };
    doc.collections.insert(
        "Palette".to_owned(),
        VariableCollection {
            name: "Palette".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "light".to_owned(),
                name: "light".to_owned(),
            }],
            variables: BTreeMap::from([(
                "primary".to_owned(),
                VariableDef {
                    name: "primary".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "light".to_owned(),
                        VariableValue::Color(ColorRgba::new(0.2, 0.5, 0.8, 1.0)),
                    )]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );
    for (id, name, tok) in [
        (&a_id, "NodeA", Some("Palette/primary".to_owned())),
        (&b_id, "NodeB", None),
        (&c_id, "NodeC", None),
    ] {
        doc.nodes.insert(
            id.clone(),
            NodeRecord {
                id: id.clone(),
                source_id: Some(SourceId::new(id.as_str()).expect("sid")),
                parent: Some(page1_id.clone()),
                kind: NodeKind::Rectangle,
                name: name.to_owned(),
                width: 60.0,
                height: 40.0,
                fills: vec![Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color: ColorRgba::new(0.2, 0.5, 0.8, 1.0),
                        token_ref: tok,
                    },
                }],
                ..Default::default()
            },
        );
    }

    let fig1 = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile initial multi-page");
    let (mut rt1, _) = compiler
        .import_fig(&fig1)
        .expect("import initial multi-page");

    // Reorder Page 1 siblings to [C, A], move B to Page 2, and dot-qualify A's token ref.
    let p1_idx = rt1
        .pages
        .iter()
        .position(|p| p.name == "Page 1")
        .expect("p1");
    let p2_idx = rt1
        .pages
        .iter()
        .position(|p| p.name == "Page 2")
        .expect("p2");
    let p2_actual_id = rt1.pages[p2_idx].id.clone();
    rt1.pages[p1_idx].root_children = vec![c_id.clone(), a_id.clone()];
    rt1.pages[p2_idx].root_children = vec![b_id.clone()];
    rt1.nodes.get_mut(&b_id).expect("b").parent = Some(p2_actual_id);
    if let PaintKind::Solid { token_ref, .. } =
        &mut rt1.nodes.get_mut(&a_id).expect("a").fills[0].kind
    {
        *token_ref = Some("Palette.primary".to_owned());
    }

    // Inject an unmodeled raw field on A in wire_store so dot-qualified token normalization proves raw reuse stays intact.
    let a_guid = rt1.nodes[&a_id].wire_guid.expect("a guid");
    {
        let preserved = rt1.preserved.as_mut().expect("preserved");
        let schema = if preserved.schema_blob.is_empty() {
            try_default_fig_schema()
                .expect("embedded fig.kiwi.bin schema")
                .clone()
        } else {
            decode_binary_schema(&preserved.schema_blob).expect("decode preserved schema")
        };
        let budget = RequestMemoryBudget::default();
        let limits = DesignLimits::default();
        let reader = WireStoreReader::open(&schema, &preserved.wire_store, &budget, &limits)
            .expect("open wire_store reader");
        let mut msg = decode_message_exact(&schema, "Message", reader.raw_bytes())
            .expect("decode wire_store message");
        let ncs = match &mut msg {
            KiwiValue::Object(map) => match map.get_mut("nodeChanges") {
                Some(KiwiValue::Array(items)) => items,
                _ => panic!("wire_store message missing nodeChanges array"),
            },
            _ => panic!("wire_store message not an object"),
        };
        let raw_a = ncs
            .iter_mut()
            .find(|nc| {
                nc.field("guid").is_some_and(|g| {
                    g.field("sessionID").and_then(KiwiValue::as_u32) == Some(a_guid.session_id)
                        && g.field("localID").and_then(KiwiValue::as_u32) == Some(a_guid.local_id)
                })
            })
            .expect("wire_store missing NodeChange for A");
        if let KiwiValue::Object(obj) = raw_a {
            obj.insert("exportSettings".to_owned(), KiwiValue::Array(Vec::new()));
        }
        let encoded_msg = encode_message_strict(&schema, "Message", &msg)
            .expect("re-encode mutated wire_store message");
        let (new_store, _res) = build_compact_wire_store(&schema, &encoded_msg, &budget, &limits)
            .expect("rebuild CompactWireStore");
        preserved.wire_store = new_store;
    }

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("compile moved & reordered");
    let wire_ncs2 = decode_fig_node_changes(&fig2);
    let wire_a = wire_ncs2[&(a_guid.session_id, a_guid.local_id)]
        .last()
        .expect("wire A");
    assert!(
        wire_a.field("exportSettings").is_some(),
        "dot-qualified token ref must not spuriously break untouched raw reuse"
    );

    let (mut rt2, _) = compiler
        .import_fig(&fig2)
        .expect("reimport moved & reordered");
    let rt2_p1 = rt2
        .pages
        .iter()
        .find(|p| p.name == "Page 1")
        .expect("rt2 p1");
    let rt2_p2 = rt2
        .pages
        .iter()
        .find(|p| p.name == "Page 2")
        .expect("rt2 p2");
    assert_eq!(rt2_p1.root_children, vec![c_id.clone(), a_id.clone()]);
    assert_eq!(rt2_p2.root_children, vec![b_id.clone()]);
    assert_eq!(rt2.nodes[&b_id].parent.as_ref(), Some(&rt2_p2.id));

    // Editing first sibling when its IR order_key is `.akdesign` "000000" must preserve wire order [C, A].
    {
        let c_node = rt2.nodes.get_mut(&c_id).expect("c");
        c_node.order_key = "000000".to_owned();
        c_node.width = 77.0;
    }
    let fig3 = compiler
        .compile_fig(&rt2, &AssetStore::new(), None)
        .expect("compile edited first sibling with 000000 order_key");
    let (rt3, _) = compiler
        .import_fig(&fig3)
        .expect("reimport edited first sibling");
    let rt3_p1 = rt3
        .pages
        .iter()
        .find(|p| p.name == "Page 1")
        .expect("rt3 p1");
    assert_eq!(
        rt3_p1.root_children,
        vec![c_id, a_id],
        "rebuilt first sibling must keep captured wire position rather than sorting after untouched sibling via 000000"
    );
}
