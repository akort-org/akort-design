use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, ColorRgba, CompiledGeometry, LayoutBox, NodeId,
    NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, PluginDataRecord,
    PreparedRenderData, PreservedFigData, SharedStyle, SharedStyleKind, SourceId,
    VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, WireGuid,
};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiDef, KiwiDefKind, KiwiField, KiwiFieldType,
    KiwiFigCompiler, KiwiSchema, KiwiValue, encode_binary_schema, encode_fig_container,
    encode_message,
};
use akort_design::traits::FigCompiler;

use crate::common::schema_with_shared_plugin_data;

fn build_shared_plugin_data_container(
    schema: &KiwiSchema,
    schema_raw: &[u8],
    rect_name: &str,
    shared_plugin_data: KiwiValue,
) -> Vec<u8> {
    let make_guid = |s: u32, l: u32| {
        KiwiValue::Object(BTreeMap::from([
            ("sessionID".to_owned(), KiwiValue::Uint(s)),
            ("localID".to_owned(), KiwiValue::Uint(l)),
        ]))
    };
    let doc_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(0, 0)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("DOCUMENT")),
        ("name".to_owned(), KiwiValue::String("Document".to_owned())),
    ]));
    let page_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 1)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("CANVAS")),
        ("name".to_owned(), KiwiValue::String("Page 1".to_owned())),
        (
            "parentIndex".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("guid".to_owned(), make_guid(0, 0)),
                ("position".to_owned(), KiwiValue::String("!".to_owned())),
            ])),
        ),
    ]));
    let rect_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 2)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        ("name".to_owned(), KiwiValue::String(rect_name.to_owned())),
        (
            "parentIndex".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("guid".to_owned(), make_guid(1, 1)),
                ("position".to_owned(), KiwiValue::String("!".to_owned())),
            ])),
        ),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(50.0)),
                ("y".to_owned(), KiwiValue::Float(50.0)),
            ])),
        ),
        ("sharedPluginData".to_owned(), shared_plugin_data),
    ]));
    let msg = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID".to_owned(), KiwiValue::Uint(0)),
        ("ackID".to_owned(), KiwiValue::Uint(0)),
        (
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![doc_nc, page_nc, rect_nc]),
        ),
    ]));
    let data = encode_message(schema, "Message", &msg).expect("encode shared plugin data msg");
    encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        schema_raw,
        &data,
    )
    .expect("encode shared plugin data container")
}

#[test]
fn foreign_plugin_data_and_shared_plugin_data_survive_roundtrip_and_edits() {
    let compiler = KiwiFigCompiler::new();
    let (ext_schema, ext_schema_raw) = schema_with_shared_plugin_data();
    let doc_guid = WireGuid::new(0, 0);
    let page_guid = WireGuid::new(1, 1);
    let rect_guid = WireGuid::new(1, 2);
    let col_guid = WireGuid::new(2, 10);
    let var_guid = WireGuid::new(2, 11);
    let style_guid = WireGuid::new(2, 12);

    let page_id = NodeId::new("page-meta");
    let rect_sid = SourceId::new("card.primary").expect("sid");
    let rect_id = NodeId::from(rect_sid.clone());

    let mut preserved = PreservedFigData {
        schema_blob: ext_schema_raw.clone(),
        ..PreservedFigData::default()
    };
    preserved
        .resource_guids
        .insert("document".to_owned(), doc_guid);
    preserved.source_to_wire.insert(page_id.clone(), page_guid);
    preserved.source_to_wire.insert(rect_id.clone(), rect_guid);
    preserved
        .resource_guids
        .insert("collection:Brand".to_owned(), col_guid);
    preserved
        .resource_guids
        .insert("variable:Brand:accent".to_owned(), var_guid);
    preserved
        .resource_guids
        .insert("style:CardFill".to_owned(), style_guid);

    // Include duplicate/multiple foreign pluginData entries on the node to verify no deduplication.
    let node_foreign_plugins = vec![
        PluginDataRecord {
            plugin_id: "com.acme.sync".to_owned(),
            key: "tag".to_owned(),
            value: "v1".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "com.acme.sync".to_owned(),
            key: "tag".to_owned(),
            value: "v1".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "com.other.audit".to_owned(),
            key: "hash".to_owned(),
            value: "abc123".to_owned(),
        },
    ];
    preserved.plugin_data.insert(
        doc_guid,
        vec![PluginDataRecord {
            plugin_id: "com.doc.meta".to_owned(),
            key: "doc-key".to_owned(),
            value: "doc-val".to_owned(),
        }],
    );
    preserved.plugin_data.insert(
        page_guid,
        vec![PluginDataRecord {
            plugin_id: "com.page.meta".to_owned(),
            key: "page-key".to_owned(),
            value: "page-val".to_owned(),
        }],
    );
    preserved
        .plugin_data
        .insert(rect_guid, node_foreign_plugins.clone());
    preserved.plugin_data.insert(
        col_guid,
        vec![PluginDataRecord {
            plugin_id: "com.tokens.sync".to_owned(),
            key: "col-id".to_owned(),
            value: "brand-v2".to_owned(),
        }],
    );
    preserved.plugin_data.insert(
        var_guid,
        vec![PluginDataRecord {
            plugin_id: "com.tokens.sync".to_owned(),
            key: "var-id".to_owned(),
            value: "accent-v2".to_owned(),
        }],
    );
    preserved.plugin_data.insert(
        style_guid,
        vec![PluginDataRecord {
            plugin_id: "com.styles.sync".to_owned(),
            key: "style-id".to_owned(),
            value: "card-fill-v2".to_owned(),
        }],
    );

    for (g, ns, k, v) in [
        (doc_guid, "shared_doc", "owner", "platform"),
        (page_guid, "shared_page", "stage", "ready"),
        (rect_guid, "tokens_studio", "fill", "brand.accent"),
        (col_guid, "tokens_studio", "collection", "Brand"),
        (var_guid, "tokens_studio", "token", "accent"),
        (style_guid, "tokens_studio", "style", "CardFill"),
    ] {
        preserved
            .shared_plugin_data
            .entry(g)
            .or_default()
            .entry(ns.to_owned())
            .or_default()
            .insert(k.to_owned(), v.to_owned());
    }

    let mut doc = AkDesignDocument {
        name: "Plugin Preservation".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![rect_id.clone()],
        }],
        preserved: Some(preserved.into()),
        ..Default::default()
    };
    doc.nodes.insert(
        rect_id.clone(),
        NodeRecord {
            id: rect_id.clone(),
            source_id: Some(rect_sid),
            wire_guid: Some(rect_guid),
            parent: Some(page_id),
            kind: NodeKind::Rectangle,
            name: "Card".to_owned(),
            width: 120.0,
            height: 80.0,
            ..Default::default()
        },
    );
    doc.collections.insert(
        "Brand".to_owned(),
        VariableCollection {
            name: "Brand".to_owned(),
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
            variables: BTreeMap::from([(
                "accent".to_owned(),
                VariableDef {
                    name: "accent".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "light".to_owned(),
                        VariableValue::Color(ColorRgba::new(0.1, 0.4, 0.9, 1.0)),
                    )]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );
    doc.styles.insert(
        "CardFill".to_owned(),
        SharedStyle {
            name: "CardFill".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.95, 0.95, 0.95, 1.0),
                    token_ref: None,
                },
            }],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );

    let fig1 = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile initial");
    let (mut rt1, _) = compiler.import_fig(&fig1).expect("import initial");
    let p1 = rt1.preserved.as_ref().expect("preserved 1");
    let rt_node_plugins = p1.plugin_data.get(&rect_guid).expect("node pluginData");
    assert_eq!(
        rt_node_plugins
            .iter()
            .filter(|r| r.plugin_id == "com.acme.sync" && r.key == "tag" && r.value == "v1")
            .count(),
        2,
        "duplicate foreign pluginData entries must not be collapsed"
    );
    assert!(
        rt_node_plugins
            .iter()
            .any(|r| r.plugin_id == "com.other.audit" && r.key == "hash")
    );
    assert_eq!(
        p1.shared_plugin_data[&rect_guid]["tokens_studio"]["fill"],
        "brand.accent"
    );
    assert_eq!(p1.plugin_data[&col_guid][0].value, "brand-v2");
    assert_eq!(p1.plugin_data[&var_guid][0].value, "accent-v2");
    assert_eq!(p1.plugin_data[&style_guid][0].value, "card-fill-v2");
    assert_eq!(
        p1.shared_plugin_data[&col_guid]["tokens_studio"]["collection"],
        "Brand"
    );
    assert_eq!(
        p1.shared_plugin_data[&var_guid]["tokens_studio"]["token"],
        "accent"
    );
    assert_eq!(
        p1.shared_plugin_data[&style_guid]["tokens_studio"]["style"],
        "CardFill"
    );

    // Now edit document name, page background, geometry, and resources AND mark node invalidated.
    rt1.name = "Renamed Plugin Preservation".to_owned();
    rt1.pages[0].background = Some(ColorRgba::new(0.2, 0.3, 0.4, 1.0));
    {
        let rect = rt1.nodes.get_mut(&rect_id).expect("rect");
        rect.width = 240.0;
        rect.height = 140.0;
        rect.transform.m02 = 33.0;
    }
    rt1.collections
        .get_mut("Brand")
        .expect("Brand")
        .default_mode = "dark".to_owned();
    rt1.collections
        .get_mut("Brand")
        .expect("Brand")
        .variables
        .get_mut("accent")
        .expect("accent")
        .description = Some("updated".to_owned());
    rt1.styles.get_mut("CardFill").expect("CardFill").paints[0].opacity = 0.75;

    let mut prepared = PreparedRenderData::default();
    prepared.invalidated_nodes.insert(rect_id.clone());
    let occ = OccurrenceId::new(rect_id.as_str());
    prepared.geometries.insert(
        occ.clone(),
        CompiledGeometry {
            node_id: occ,
            layout: LayoutBox {
                x: 33.0,
                y: 12.0,
                width: 240.0,
                height: 140.0,
                render_x: 33.0,
                render_y: 12.0,
                render_width: 240.0,
                render_height: 140.0,
            },
            derived_text: None,
        },
    );

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), Some(&prepared))
        .expect("compile edited");
    let (rt2, _) = compiler.import_fig(&fig2).expect("import edited");
    assert_eq!(rt2.name, "Renamed Plugin Preservation");
    let rt2_bg = rt2.pages[0].background.expect("edited page background");
    assert!((rt2_bg.r - 0.2).abs() < 1e-4 && (rt2_bg.g - 0.3).abs() < 1e-4);
    let p2 = rt2.preserved.as_ref().expect("preserved 2");
    assert_eq!(
        p2.plugin_data[&rect_guid]
            .iter()
            .filter(|r| r.plugin_id == "com.acme.sync" && r.key == "tag" && r.value == "v1")
            .count(),
        2
    );
    assert_eq!(
        p2.shared_plugin_data[&rect_guid]["tokens_studio"]["fill"],
        "brand.accent"
    );
    assert_eq!(p2.plugin_data[&doc_guid][0].value, "doc-val");
    assert_eq!(p2.plugin_data[&page_guid][0].value, "page-val");
    assert_eq!(p2.plugin_data[&col_guid][0].value, "brand-v2");
    assert_eq!(p2.plugin_data[&var_guid][0].value, "accent-v2");
    assert_eq!(p2.plugin_data[&style_guid][0].value, "card-fill-v2");
    assert_eq!(
        p2.shared_plugin_data[&col_guid]["tokens_studio"]["collection"],
        "Brand"
    );
    assert_eq!(
        p2.shared_plugin_data[&var_guid]["tokens_studio"]["token"],
        "accent"
    );
    assert_eq!(
        p2.shared_plugin_data[&style_guid]["tokens_studio"]["style"],
        "CardFill"
    );
    assert_eq!(
        p2.shared_plugin_data[&doc_guid]["shared_doc"]["owner"],
        "platform"
    );
    assert_eq!(
        p2.shared_plugin_data[&page_guid]["shared_page"]["stage"],
        "ready"
    );

    // Verify repeated `shared_plugin_data_<ns>` pluginData entries stay verbatim in plugin_data in wire order.
    let mut rep_preserved = PreservedFigData::default();
    rep_preserved
        .source_to_wire
        .insert(NodeId::new("p1"), page_guid);
    rep_preserved
        .source_to_wire
        .insert(NodeId::new("r1"), rect_guid);
    let rep_records = vec![
        PluginDataRecord {
            plugin_id: "shared_plugin_data_dupns".to_owned(),
            key: "same_key".to_owned(),
            value: "first_val".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "shared_plugin_data_dupns".to_owned(),
            key: "same_key".to_owned(),
            value: "second_val".to_owned(),
        },
    ];
    rep_preserved
        .plugin_data
        .insert(rect_guid, rep_records.clone());
    let mut rep_doc = AkDesignDocument {
        name: "Repeated Shared".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("p1"),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("r1")],
        }],
        preserved: Some(rep_preserved.into()),
        ..Default::default()
    };
    rep_doc.nodes.insert(
        NodeId::new("r1"),
        NodeRecord {
            id: NodeId::new("r1"),
            wire_guid: Some(rect_guid),
            parent: Some(NodeId::new("p1")),
            kind: NodeKind::Rectangle,
            name: "DupRect".to_owned(),
            width: 40.0,
            height: 40.0,
            ..Default::default()
        },
    );
    let rep_fig1 = compiler
        .compile_fig(&rep_doc, &AssetStore::new(), None)
        .expect("compile repeated shared");
    let (mut rep_rt1, _) = compiler
        .import_fig(&rep_fig1)
        .expect("import repeated shared");
    let rep_p1 = rep_rt1.preserved.as_ref().expect("rep preserved 1");
    assert!(
        !rep_p1.shared_plugin_data.contains_key(&rect_guid),
        "shared_plugin_data_<ns> pluginData entries must not be reclassified into shared_plugin_data"
    );
    assert_eq!(rep_p1.plugin_data[&rect_guid], rep_records);
    let rep_r1_id = rep_rt1
        .nodes
        .values()
        .find(|n| n.name == "DupRect")
        .expect("DupRect")
        .id
        .clone();
    rep_rt1.nodes.get_mut(&rep_r1_id).expect("r1").width = 88.0;
    let rep_fig2 = compiler
        .compile_fig(&rep_rt1, &AssetStore::new(), None)
        .expect("recompile repeated shared after edit");
    let (rep_rt2, _) = compiler
        .import_fig(&rep_fig2)
        .expect("reimport repeated shared");
    let rep_p2 = rep_rt2.preserved.as_ref().expect("rep preserved 2");
    assert!(!rep_p2.shared_plugin_data.contains_key(&rect_guid));
    assert_eq!(rep_p2.plugin_data[&rect_guid], rep_records);

    // Also verify dedicated schema-level `sharedPluginData` field (both array AND non-array wrapper) round-trips.
    let nc_def_idx = ext_schema.defs_by_name["NodeChange"];
    let ext_container = build_shared_plugin_data_container(
        &ext_schema,
        &ext_schema_raw,
        "ExtRect",
        KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
            (
                "namespace".to_owned(),
                KiwiValue::String("ext_ns".to_owned()),
            ),
            ("key".to_owned(), KiwiValue::String("k".to_owned())),
            ("value".to_owned(), KiwiValue::String("v".to_owned())),
        ]))]),
    );

    let (mut ext_doc, ext_assets) = compiler.import_fig(&ext_container).expect("import ext fig");
    let ext_p = ext_doc.preserved.as_ref().expect("ext preserved");
    assert_eq!(ext_p.shared_plugin_data[&rect_guid]["ext_ns"]["k"], "v");
    assert!(
        ext_p
            .node_unmodeled_fields
            .get(&rect_guid)
            .is_none_or(|m| !m.contains_key("sharedPluginData")),
        "sharedPluginData must be modeled, not duplicated in node_unmodeled_fields"
    );

    let ext_rect_id = ext_doc
        .nodes
        .values()
        .find(|n| n.name == "ExtRect")
        .expect("ExtRect")
        .id
        .clone();
    ext_doc.nodes.get_mut(&ext_rect_id).expect("rect").width = 123.0;
    let ext_recompiled = compiler
        .compile_fig(&ext_doc, &ext_assets, None)
        .expect("recompile ext fig after edit");
    let (ext_rt, _) = compiler
        .import_fig(&ext_recompiled)
        .expect("reimport ext fig");
    assert_eq!(
        ext_rt.preserved.as_ref().expect("p").shared_plugin_data[&rect_guid]["ext_ns"]["k"],
        "v"
    );

    // Non-array object-wrapper `sharedPluginData` schema must emit Object{entries: [...]} instead of Array.
    let mut map_schema = ext_schema.clone();
    let map_def_idx = map_schema.defs.len();
    map_schema.defs.push(KiwiDef {
        name: "SharedPluginDataMap".to_owned(),
        kind: KiwiDefKind::Message,
        fields: vec![KiwiField {
            name: "entries".to_owned(),
            field_type: Some(KiwiFieldType::Named("SharedPluginDataEntry".to_owned())),
            is_array: true,
            value: 1,
        }],
        fields_by_id: BTreeMap::from([(1, 0)]),
        fields_by_name: BTreeMap::from([("entries".to_owned(), 0)]),
        enum_by_value: BTreeMap::new(),
        enum_by_name: BTreeMap::new(),
    });
    map_schema
        .defs_by_name
        .insert("SharedPluginDataMap".to_owned(), map_def_idx);
    let nc_def_map = &mut map_schema.defs[nc_def_idx];
    let sp_idx = nc_def_map.fields_by_name["sharedPluginData"];
    nc_def_map.fields[sp_idx].field_type =
        Some(KiwiFieldType::Named("SharedPluginDataMap".to_owned()));
    nc_def_map.fields[sp_idx].is_array = false;

    let map_schema_raw = encode_binary_schema(&map_schema).expect("encode map schema");
    let map_container = build_shared_plugin_data_container(
        &map_schema,
        &map_schema_raw,
        "MapRect",
        KiwiValue::Object(BTreeMap::from([(
            "entries".to_owned(),
            KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
                (
                    "namespace".to_owned(),
                    KiwiValue::String("map_ns".to_owned()),
                ),
                ("key".to_owned(), KiwiValue::String("mk".to_owned())),
                ("value".to_owned(), KiwiValue::String("mv".to_owned())),
            ]))]),
        )])),
    );
    let (mut map_doc, map_assets) = compiler.import_fig(&map_container).expect("import map fig");
    let map_rect_id = map_doc
        .nodes
        .values()
        .find(|n| n.name == "MapRect")
        .expect("MapRect")
        .id
        .clone();
    map_doc.nodes.get_mut(&map_rect_id).expect("rect").width = 144.0;
    let map_recompiled = compiler
        .compile_fig(&map_doc, &map_assets, None)
        .expect("recompile non-array sharedPluginData schema after edit");
    let (map_rt, _) = compiler
        .import_fig(&map_recompiled)
        .expect("reimport non-array sharedPluginData");
    assert_eq!(
        map_rt.preserved.as_ref().expect("p").shared_plugin_data[&rect_guid]["map_ns"]["mk"],
        "mv"
    );

    // Object-wrapper schema whose entry uses `pluginID` instead of `namespace` must also round-trip symmetrically.
    let mut pid_schema = map_schema.clone();
    let pid_entry_idx = pid_schema.defs_by_name["SharedPluginDataEntry"];
    let pid_entry_def = &mut pid_schema.defs[pid_entry_idx];
    pid_entry_def.fields[0].name = "pluginID".to_owned();
    pid_entry_def.fields_by_name.remove("namespace");
    pid_entry_def
        .fields_by_name
        .insert("pluginID".to_owned(), 0);
    let pid_schema_raw = encode_binary_schema(&pid_schema).expect("encode pid schema");
    let pid_container = build_shared_plugin_data_container(
        &pid_schema,
        &pid_schema_raw,
        "PidMapRect",
        KiwiValue::Object(BTreeMap::from([(
            "entries".to_owned(),
            KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
                (
                    "pluginID".to_owned(),
                    KiwiValue::String("pid_ns".to_owned()),
                ),
                ("key".to_owned(), KiwiValue::String("pk".to_owned())),
                ("value".to_owned(), KiwiValue::String("pv".to_owned())),
            ]))]),
        )])),
    );
    let (mut pid_doc, pid_assets) = compiler.import_fig(&pid_container).expect("import pid fig");
    assert_eq!(
        pid_doc.preserved.as_ref().expect("p").shared_plugin_data[&rect_guid]["pid_ns"]["pk"],
        "pv"
    );
    let pid_rect_id = pid_doc
        .nodes
        .values()
        .find(|n| n.name == "PidMapRect")
        .expect("PidMapRect")
        .id
        .clone();
    pid_doc.nodes.get_mut(&pid_rect_id).expect("rect").width = 160.0;
    let pid_recompiled = compiler
        .compile_fig(&pid_doc, &pid_assets, None)
        .expect("recompile pluginID wrapper schema after edit");
    let (pid_rt, _) = compiler
        .import_fig(&pid_recompiled)
        .expect("reimport pluginID wrapper schema");
    assert_eq!(
        pid_rt.preserved.as_ref().expect("p").shared_plugin_data[&rect_guid]["pid_ns"]["pk"],
        "pv"
    );
}
