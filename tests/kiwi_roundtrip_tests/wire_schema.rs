use std::collections::{BTreeMap, BTreeSet};

use akort_design::fixtures::{KIWI_SCHEMA_BIN, openpencil_golden_fig_bytes};
use akort_design::ir::hash::sha256_hex;
use akort_design::ir::{
    AkDesignDocument, AssetStore, CompiledGeometry, DocumentColorProfile, InstanceOverride,
    LayoutBox, LayoutMode, LineHeight, NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue,
    PageMeta, PluginDataRecord, PreparedRenderData, PreservedFigData, RawWireField, SourceId,
    TextData, WireGuid,
};
use akort_design::kiwi::{
    ByteReader, ByteWriter, KiwiFigCompiler, KiwiValue, WireStoreReader, decode_binary_schema,
    decode_fig_container, decode_message, encode_binary_schema, encode_field_with_budget,
    read_zip_archive, try_default_fig_schema,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::traits::FigCompiler;
use akort_design::vcs::validate_document_invariants;

#[test]
fn wire_primitives_and_schema_roundtrip() {
    let mut w = ByteWriter::new();
    w.write_byte(0xab);
    w.write_bool(true);
    w.write_bool(false);
    for v in [0_u32, 1, 127, 128, 16_384, u32::MAX] {
        w.write_var_uint(v);
    }
    for v in [0_i32, 1, -1, 63, -64, 123_456, -123_456, i32::MAX, i32::MIN] {
        w.write_var_int(v);
    }
    for v in [
        0_u64,
        1,
        127,
        128,
        1_u64 << 32,
        1_u64 << 56,
        (1_u64 << 56) - 1,
        u64::MAX,
    ] {
        w.write_var_uint64(v);
    }
    for v in [0_i64, 1, -1, i64::MAX, i64::MIN, -9_876_543_210] {
        w.write_var_int64(v);
    }
    for f in [
        0.0_f32,
        1.0,
        -1.5,
        3.25,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ] {
        w.write_var_float(f);
    }
    w.write_string("Hello 👋 Akort").expect("write string");
    w.write_byte_array(&[1, 2, 3, 4, 255]).expect("write bytes");

    let bytes = w.into_vec();
    let mut r = ByteReader::new(&bytes);
    assert_eq!(r.read_byte().expect("byte"), 0xab);
    assert!(r.read_bool().expect("bool true"));
    assert!(!r.read_bool().expect("bool false"));
    for expected in [0_u32, 1, 127, 128, 16_384, u32::MAX] {
        assert_eq!(r.read_var_uint().expect("varuint"), expected);
    }
    for expected in [0_i32, 1, -1, 63, -64, 123_456, -123_456, i32::MAX, i32::MIN] {
        assert_eq!(r.read_var_int().expect("varint"), expected);
    }
    for expected in [
        0_u64,
        1,
        127,
        128,
        1_u64 << 32,
        1_u64 << 56,
        (1_u64 << 56) - 1,
        u64::MAX,
    ] {
        assert_eq!(r.read_var_uint64().expect("varuint64"), expected);
    }
    for expected in [0_i64, 1, -1, i64::MAX, i64::MIN, -9_876_543_210] {
        assert_eq!(r.read_var_int64().expect("varint64"), expected);
    }
    assert_eq!(r.read_var_float().expect("f 0.0"), 0.0);
    assert_eq!(r.read_var_float().expect("f 1.0"), 1.0);
    assert_eq!(r.read_var_float().expect("f -1.5"), -1.5);
    assert_eq!(r.read_var_float().expect("f 3.25"), 3.25);
    assert_eq!(r.read_var_float().expect("f inf"), f32::INFINITY);
    assert_eq!(r.read_var_float().expect("f -inf"), f32::NEG_INFINITY);
    assert!(r.read_var_float().expect("f nan").is_nan());
    assert_eq!(r.read_string().expect("str"), "Hello 👋 Akort");
    assert_eq!(r.read_byte_array().expect("bytes"), vec![1, 2, 3, 4, 255]);
    assert!(r.is_eof());

    let schema = decode_binary_schema(KIWI_SCHEMA_BIN).expect("decode embedded schema");
    let reencoded = encode_binary_schema(&schema).expect("reencode embedded schema");
    assert_eq!(reencoded, KIWI_SCHEMA_BIN);
}

#[test]
fn decode_openpencil_golden_fig_and_compile_deterministically() {
    let compiler = KiwiFigCompiler::new();
    let golden = openpencil_golden_fig_bytes();

    let (doc, assets) = compiler
        .import_fig(golden)
        .expect("golden .fig fixture must decode cleanly");

    assert_eq!(doc.color_profile, DocumentColorProfile::Srgb);
    assert_eq!(doc.pages.len(), 1);
    assert_eq!(doc.pages[0].name, "Golden");
    assert_eq!(doc.pages[0].root_children.len(), 1);
    assert_eq!(doc.nodes.len(), 3);

    let artboard_id = &doc.pages[0].root_children[0];
    let artboard = doc.nodes.get(artboard_id).expect("artboard node");
    assert_eq!(artboard.name, "Artboard");
    assert_eq!(artboard.kind, NodeKind::Frame);
    assert!(artboard.is_artboard);
    assert!((artboard.width - 320.0).abs() < 1e-3);
    assert!((artboard.height - 180.0).abs() < 1e-3);
    assert!(!artboard.clips_content);
    assert_eq!(artboard.fills.len(), 1);
    let al = artboard.auto_layout.as_ref().expect("artboard auto layout");
    assert_eq!(al.mode, LayoutMode::Vertical);
    assert!((al.gap - 12.0).abs() < 1e-3);
    assert!((al.padding.top - 20.0).abs() < 1e-3);
    assert_eq!(artboard.children.len(), 2);

    let accent = doc.nodes.get(&artboard.children[0]).expect("accent node");
    assert_eq!(accent.name, "Accent");
    assert_eq!(accent.kind, NodeKind::Rectangle);
    assert!((accent.width - 120.0).abs() < 1e-3);
    assert!((accent.height - 40.0).abs() < 1e-3);
    assert!((accent.corner_radii.top_left - 8.0).abs() < 1e-3);

    let title = doc.nodes.get(&artboard.children[1]).expect("title node");
    assert_eq!(title.name, "Title");
    assert_eq!(title.kind, NodeKind::Text);
    let td = title.text.as_ref().expect("title text data");
    assert_eq!(td.content, "Akort Golden");
    assert!((td.default_style.font_size - 16.0).abs() < 1e-3);
    assert_eq!(td.default_style.line_height, LineHeight::Auto);

    let preserved = doc.preserved.as_ref().expect("preserved fig data");
    assert_eq!(preserved.container_version, 101);
    assert_eq!(preserved.schema_blob, KIWI_SCHEMA_BIN);
    let title_guid = title.wire_guid.expect("title wire guid");
    assert!(preserved.derived_text.contains_key(&title_guid));
    assert!(preserved.saved_geometry.contains_key(&title_guid));
    assert!(preserved.has_wire_node(title_guid));
    let doc_guid = preserved
        .resource_guids
        .get("document")
        .copied()
        .expect("document guid");
    let doc_plugins = preserved
        .plugin_data
        .get(&doc_guid)
        .expect("open-pencil document pluginData preserved");
    assert!(
        doc_plugins
            .iter()
            .any(|p| p.plugin_id == "open-pencil" && p.key == "documentId")
    );

    let compiled_a = compiler
        .compile_fig(&doc, &assets, None)
        .expect("first compile of imported golden fig");
    let compiled_b = compiler
        .compile_fig(&doc, &assets, None)
        .expect("second compile of imported golden fig");
    assert_eq!(sha256_hex(&compiled_a), sha256_hex(&compiled_b));
    assert_eq!(compiled_a, compiled_b);

    let (reimported, _) = compiler
        .import_fig(&compiled_a)
        .expect("reimport compiled golden fig");
    assert_eq!(reimported.pages.len(), 1);
    assert_eq!(reimported.nodes.len(), 3);
    let rt_title = reimported
        .nodes
        .values()
        .find(|n| n.name == "Title")
        .expect("reimported title");
    assert_eq!(
        rt_title.text.as_ref().expect("rt text").content,
        "Akort Golden"
    );
    let rt_preserved = reimported.preserved.as_ref().expect("rt preserved");
    assert!(
        rt_preserved
            .plugin_data
            .get(&doc_guid)
            .expect("foreign plugin preserved across recompile")
            .iter()
            .any(|p| p.plugin_id == "open-pencil" && p.key == "documentId")
    );
}

#[test]
fn raw_fig_kiwi_container_imports_without_zip_wrapper() {
    let compiler = KiwiFigCompiler::new();
    let zip = read_zip_archive(openpencil_golden_fig_bytes()).expect("read golden zip");
    let raw_canvas = &zip["canvas.fig"];

    let (doc, _) = compiler
        .import_fig(raw_canvas)
        .expect("raw fig-kiwi container must import directly");
    assert_eq!(doc.pages.len(), 1);
    assert_eq!(doc.nodes.len(), 3);
}

#[test]
fn duplicate_imported_semantic_ids_disambiguate_node_id_and_source_id() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-1");
    let rect_a_id = NodeId::new("rect-a");
    let rect_b_id = NodeId::new("rect-b");
    let dup_sid = SourceId::new("dup.card").expect("valid sid");

    let mut doc = AkDesignDocument {
        name: "Duplicate Semantic ID".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![rect_a_id.clone(), rect_b_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        rect_a_id.clone(),
        NodeRecord {
            id: rect_a_id,
            source_id: Some(dup_sid.clone()),
            wire_guid: Some(WireGuid::new(1, 10)),
            parent: Some(page_id.clone()),
            kind: NodeKind::Rectangle,
            name: "First".to_owned(),
            width: 100.0,
            height: 60.0,
            ..Default::default()
        },
    );
    doc.nodes.insert(
        rect_b_id.clone(),
        NodeRecord {
            id: rect_b_id,
            source_id: Some(dup_sid),
            wire_guid: Some(WireGuid::new(1, 11)),
            parent: Some(page_id),
            kind: NodeKind::Rectangle,
            name: "Second".to_owned(),
            width: 120.0,
            height: 60.0,
            ..Default::default()
        },
    );

    let fig = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile fig with duplicate semantic_id");
    let (rt1, _) = compiler.import_fig(&fig).expect("import 1");
    let (rt1_again, _) = compiler.import_fig(&fig).expect("import 2");

    assert_eq!(rt1.nodes.len(), 2);
    validate_document_invariants(&rt1).expect("imported doc must have unique SourceIds");
    let source_ids: BTreeSet<&str> = rt1
        .nodes
        .values()
        .filter_map(|n| n.source_id.as_ref().map(SourceId::as_str))
        .collect();
    assert_eq!(source_ids.len(), 2);
    assert!(source_ids.contains("dup.card"));
    assert!(source_ids.iter().any(|s| s.starts_with("dup.card-g")));
    assert_eq!(
        rt1.nodes.keys().collect::<Vec<_>>(),
        rt1_again.nodes.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        rt1.nodes.values().map(|n| &n.source_id).collect::<Vec<_>>(),
        rt1_again
            .nodes
            .values()
            .map(|n| &n.source_id)
            .collect::<Vec<_>>()
    );

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("re-export disambiguated doc");
    let (rt2, _) = compiler.import_fig(&fig2).expect("re-import");
    validate_document_invariants(&rt2).expect("re-imported doc remains valid");
    assert_eq!(
        rt1.nodes.keys().collect::<Vec<_>>(),
        rt2.nodes.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        rt1.nodes.values().map(|n| &n.source_id).collect::<Vec<_>>(),
        rt2.nodes.values().map(|n| &n.source_id).collect::<Vec<_>>()
    );
}

#[test]
fn clearing_managed_akort_plugin_fields_strips_stale_payload_while_preserving_foreign_plugins() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-1");
    let comp_id = NodeId::new("comp.button");
    let label_id = NodeId::new("comp.label");
    let inst_id = NodeId::new("hero.btn");
    let inst_guid = WireGuid::new(1, 42);
    let foreign_record = PluginDataRecord {
        plugin_id: "com.acme.foreign".to_owned(),
        key: "meta".to_owned(),
        value: "keep-me".to_owned(),
    };

    let mut preserved = PreservedFigData::default();
    preserved.source_to_wire.insert(inst_id.clone(), inst_guid);
    preserved
        .plugin_data
        .insert(inst_guid, vec![foreign_record.clone()]);

    let mut doc = AkDesignDocument {
        name: "Strip Managed PluginData".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![comp_id.clone(), inst_id.clone()],
        }],
        preserved: Some(preserved.into()),
        ..Default::default()
    };
    doc.nodes.insert(
        comp_id.clone(),
        NodeRecord {
            id: comp_id.clone(),
            source_id: Some(SourceId::new("comp.button").expect("sid")),
            parent: Some(page_id.clone()),
            children: vec![label_id.clone()],
            kind: NodeKind::Component,
            name: "Button".to_owned(),
            width: 120.0,
            height: 40.0,
            ..Default::default()
        },
    );
    doc.nodes.insert(
        label_id.clone(),
        NodeRecord {
            id: label_id.clone(),
            source_id: Some(SourceId::new("comp.label").expect("sid")),
            parent: Some(comp_id.clone()),
            kind: NodeKind::Text,
            name: "Label".to_owned(),
            width: 80.0,
            height: 20.0,
            text: Some(TextData {
                content: "Default".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        inst_id.clone(),
        NodeRecord {
            id: inst_id.clone(),
            source_id: Some(SourceId::new("hero.btn").expect("sid")),
            wire_guid: Some(inst_guid),
            parent: Some(page_id),
            kind: NodeKind::Instance,
            name: "Hero Button".to_owned(),
            width: 120.0,
            height: 40.0,
            component_id: Some(comp_id),
            slot_name: Some("cta".to_owned()),
            instance_overrides: vec![InstanceOverride {
                target_path: "comp.label".to_owned(),
                value: OverrideValue::Text("Buy Now".to_owned()),
            }],
            ..Default::default()
        },
    );

    let fig1 = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile initial");
    let (mut rt1, _) = compiler.import_fig(&fig1).expect("import initial");
    let rt1_inst_guid = rt1.nodes[&inst_id].wire_guid.expect("inst guid");
    assert_eq!(rt1.nodes[&inst_id].instance_overrides.len(), 1);
    assert_eq!(rt1.nodes[&inst_id].slot_name.as_deref(), Some("cta"));

    {
        let inst = rt1.nodes.get_mut(&inst_id).expect("inst");
        inst.instance_overrides.clear();
        inst.slot_name = None;
        inst.source_id = None;
    }

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("compile cleared");
    let (rt2, _) = compiler.import_fig(&fig2).expect("import cleared");
    let rt2_inst = rt2
        .nodes
        .values()
        .find(|n| n.wire_guid == Some(rt1_inst_guid))
        .expect("re-imported instance");
    assert!(
        rt2_inst.instance_overrides.is_empty(),
        "cleared instance_overrides must not be restored from stale pluginData"
    );
    assert!(
        rt2_inst.slot_name.is_none(),
        "cleared slot_name must not be restored from stale pluginData"
    );
    assert!(
        rt2_inst.source_id.is_none(),
        "cleared source_id must not be restored from stale pluginData"
    );
    let rt2_plugins = rt2
        .preserved
        .as_ref()
        .and_then(|p| p.plugin_data.get(&rt1_inst_guid))
        .expect("foreign pluginData must survive");
    assert!(
        !rt2_plugins.iter().any(|r| r.plugin_id == "akort.design"),
        "stale akort.design pluginData entries must be stripped when fields are cleared"
    );
    assert!(rt2_plugins.contains(&foreign_record));
}

#[test]
fn invalidated_node_preserves_export_settings_and_drops_stale_layout_fields() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-1");
    let card_id = NodeId::new("card.root");

    let mut doc = AkDesignDocument {
        name: "Invalidated ExportSettings".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![card_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        card_id.clone(),
        NodeRecord {
            id: card_id.clone(),
            source_id: Some(SourceId::new("card.root").expect("sid")),
            parent: Some(page_id),
            kind: NodeKind::Rectangle,
            name: "Card".to_owned(),
            width: 100.0,
            height: 50.0,
            ..Default::default()
        },
    );

    let fig1 = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile initial");
    let (mut rt1, _) = compiler.import_fig(&fig1).expect("import initial");
    let card_guid = rt1.nodes[&card_id].wire_guid.expect("card guid");

    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let budget = RequestMemoryBudget::default();
    let limits = DesignLimits::default();
    let es_field = schema
        .field_of("NodeChange", "exportSettings")
        .expect("NodeChange.exportSettings schema field");
    let export_settings = KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
        ("suffix".to_owned(), KiwiValue::String("@2x".to_owned())),
        ("imageType".to_owned(), KiwiValue::enum_named("PNG")),
        (
            "constraint".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("type".to_owned(), KiwiValue::enum_named("CONTENT_SCALE")),
                ("value".to_owned(), KiwiValue::Float(2.0)),
            ])),
        ),
    ]))]);
    let (es_bytes, _es_res) = encode_field_with_budget(schema, es_field, &export_settings, &budget)
        .expect("encode exportSettings field");

    let dt_field = schema
        .field_of("NodeChange", "derivedTextData")
        .expect("NodeChange.derivedTextData schema field");
    let stale_dt = KiwiValue::Object(BTreeMap::from([(
        "layoutSize".to_owned(),
        KiwiValue::Object(BTreeMap::from([
            ("x".to_owned(), KiwiValue::Float(1.0)),
            ("y".to_owned(), KiwiValue::Float(1.0)),
        ])),
    )]));
    let (dt_bytes, _dt_res) = encode_field_with_budget(schema, dt_field, &stale_dt, &budget)
        .expect("encode derivedTextData field");

    let unmodeled = rt1
        .preserved
        .as_mut()
        .expect("preserved")
        .node_unmodeled_fields
        .entry(card_guid)
        .or_default();
    unmodeled.insert(
        "exportSettings".to_owned(),
        RawWireField {
            kiwi_bytes: es_bytes,
        },
    );
    unmodeled.insert(
        "derivedTextData".to_owned(),
        RawWireField {
            kiwi_bytes: dt_bytes,
        },
    );

    let occ = OccurrenceId::new(card_id.as_str());
    let mut prepared = PreparedRenderData::default();
    prepared.invalidated_nodes.insert(card_id.clone());
    prepared.geometries.insert(
        occ.clone(),
        CompiledGeometry {
            node_id: occ,
            layout: LayoutBox {
                x: 24.0,
                y: 16.0,
                width: 220.0,
                height: 90.0,
                render_x: 24.0,
                render_y: 16.0,
                render_width: 220.0,
                render_height: 90.0,
            },
            derived_text: None,
        },
    );

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), Some(&prepared))
        .expect("compile invalidated");
    let zip = read_zip_archive(&fig2).expect("read fig2 zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode fig2 canvas.fig");
    let wire_schema = decode_binary_schema(&container.schema_raw).expect("decode fig2 schema");
    let wire_msg =
        decode_message(&wire_schema, "Message", &container.data_raw).expect("decode fig2 msg");
    let wire_card = wire_msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges")
        .iter()
        .rev()
        .find(|nc| {
            nc.field("guid").is_some_and(|g| {
                g.field("sessionID").and_then(KiwiValue::as_u32) == Some(card_guid.session_id)
                    && g.field("localID").and_then(KiwiValue::as_u32) == Some(card_guid.local_id)
            })
        })
        .expect("wire card");
    let wire_es = wire_card
        .field("exportSettings")
        .and_then(KiwiValue::as_array)
        .expect("exportSettings must survive layout invalidation");
    assert_eq!(
        wire_es[0].field("suffix").and_then(KiwiValue::as_str),
        Some("@2x")
    );
    assert_eq!(
        wire_es[0].field("imageType").and_then(KiwiValue::as_str),
        Some("PNG")
    );
    assert!(
        wire_card.field("derivedTextData").is_none(),
        "stale derivedTextData must be dropped on invalidation"
    );
    assert!(
        (wire_card
            .field("size")
            .and_then(|s| s.field("x"))
            .and_then(KiwiValue::as_f32)
            .expect("size x")
            - 220.0)
            .abs()
            < 1e-3
    );

    let (rt2, _) = compiler.import_fig(&fig2).expect("import invalidated");
    let rt2_p = rt2.preserved.as_ref().expect("rt2 preserved");
    let rt2_schema = if rt2_p.schema_blob.is_empty() {
        try_default_fig_schema()
            .expect("embedded fig.kiwi.bin schema")
            .clone()
    } else {
        decode_binary_schema(&rt2_p.schema_blob).expect("decode rt2 schema")
    };
    let rt2_reader = WireStoreReader::open(&rt2_schema, &rt2_p.wire_store, &budget, &limits)
        .expect("open rt2 wire_store");
    let (rt2_card_nc, _rt2_res) = rt2_reader
        .decode_primary_node_change(&rt2_schema, &rt2_p.wire_store, card_guid, &budget, &limits)
        .expect("decode rt2 card NodeChange")
        .expect("rt2 card NodeChange present in wire_store");
    let rt2_es = rt2_card_nc
        .field("exportSettings")
        .and_then(KiwiValue::as_array)
        .expect("exportSettings must remain preserved in wire_store after round-trip of invalidated node");
    assert_eq!(
        rt2_es[0].field("suffix").and_then(KiwiValue::as_str),
        Some("@2x")
    );
    assert_eq!(
        rt2_es[0].field("imageType").and_then(KiwiValue::as_str),
        Some("PNG")
    );
}
