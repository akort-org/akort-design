use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, DerivedTextData, DerivedTextGlyph, Effect, EffectKind,
    NodeId, NodeKind, NodeRecord, PageMeta, Paint, PaintKind, PluginDataRecord, PreservedFigData,
    PropertyValue, RawBlobRef, RawWireField, SourceId, TextData, UnknownEffectRaw, UnknownPaintRaw,
    WireGuid,
};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiFigCompiler, KiwiValue, WireStoreReader,
    ZipWriteEntry, decode_binary_schema, encode_field_with_budget, encode_fig_container,
    encode_message, read_zip_archive, try_default_fig_schema, write_zip_archive,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::traits::FigCompiler;

use crate::common::{KITCHEN_SINK_FIG_BYTES, decode_fig_message_parts, sha256_hex};

#[test]
fn preserved_foreign_plugin_data_and_exotic_wire_types_roundtrip() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-exotic");
    let exotic_sid = SourceId::new("exotic.layer").expect("sid");
    let exotic_id = NodeId::from(exotic_sid.clone());
    let text_path_sid = SourceId::new("exotic.curved-text").expect("sid");
    let text_path_id = NodeId::from(text_path_sid.clone());
    let exotic_guid = WireGuid::new(9, 42);

    let mut preserved = PreservedFigData::default();
    preserved.plugin_data.insert(
        exotic_guid,
        vec![PluginDataRecord {
            plugin_id: "com.thirdparty.design-tokens".to_owned(),
            key: "opaque-blob".to_owned(),
            value: "{\"version\":3}".to_owned(),
        }],
    );

    let mut doc = AkDesignDocument {
        name: "Exotic Roundtrip".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Exotic Page".to_owned(),
            background: None,
            root_children: vec![exotic_id.clone(), text_path_id.clone()],
        }],
        preserved: Some(preserved.into()),
        ..Default::default()
    };

    doc.nodes.insert(
        exotic_id.clone(),
        NodeRecord {
            id: exotic_id.clone(),
            source_id: Some(exotic_sid.clone()),
            wire_guid: Some(exotic_guid),
            parent: Some(page_id.clone()),
            kind: NodeKind::Rectangle,
            name: "ExoticCard".to_owned(),
            width: 100.0,
            height: 100.0,
            fills: vec![
                Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Pattern {
                        raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::from(
                            [
                                (
                                    "type".to_owned(),
                                    PropertyValue::String("PATTERN".to_owned()),
                                ),
                                ("scale".to_owned(), PropertyValue::Float(2.0)),
                                ("spacing".to_owned(), PropertyValue::Float(4.0)),
                            ],
                        ))),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.9,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Video {
                        video_hash: "aabbccddeeff00112233445566778899aabbccdd".to_owned(),
                        poster_hash: Some("1122334455667788990011223344556677889900".to_owned()),
                    },
                },
            ],
            effects: vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::Exotic {
                    kind: "GLASS".to_owned(),
                    raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(BTreeMap::from([
                        ("type".to_owned(), PropertyValue::String("GLASS".to_owned())),
                        ("radius".to_owned(), PropertyValue::Float(6.0)),
                        ("refractionRadius".to_owned(), PropertyValue::Float(12.0)),
                    ]))),
                },
            }],
            ..Default::default()
        },
    );

    doc.nodes.insert(
        text_path_id.clone(),
        NodeRecord {
            id: text_path_id.clone(),
            source_id: Some(text_path_sid),
            parent: Some(page_id),
            kind: NodeKind::TextPath,
            name: "Curved".to_owned(),
            width: 200.0,
            height: 60.0,
            text: Some(TextData {
                content: "Curved Path Text".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );

    let fig_bytes = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile exotic doc");
    let (rt_doc, _) = compiler
        .import_fig(&fig_bytes)
        .expect("reimport exotic doc");

    let rt_exotic = rt_doc.nodes.get(&exotic_id).expect("rt exotic node");
    assert_eq!(rt_exotic.source_id, Some(exotic_sid));
    assert!(matches!(
        &rt_exotic.fills[0].kind,
        PaintKind::Pattern { raw } if !raw.kiwi_bytes.is_empty()
    ));
    assert!(matches!(
        &rt_exotic.fills[1].kind,
        PaintKind::Video { video_hash, poster_hash }
            if video_hash == "aabbccddeeff00112233445566778899aabbccdd"
            && poster_hash.as_deref() == Some("1122334455667788990011223344556677889900")
    ));
    assert!(matches!(
        &rt_exotic.effects[0].kind,
        EffectKind::Exotic { kind, raw } if kind == "GLASS" && !raw.kiwi_bytes.is_empty()
    ));

    let rt_plugins = rt_doc
        .preserved
        .as_ref()
        .and_then(|p| p.plugin_data.get(&exotic_guid))
        .expect("plugin data retained");
    assert!(
        rt_plugins
            .iter()
            .any(|p| p.plugin_id == "com.thirdparty.design-tokens"
                && p.key == "opaque-blob"
                && p.value == "{\"version\":3}")
    );
    assert!(rt_plugins.iter().any(|p| p.plugin_id == "akort.design"
        && p.key == "semantic_id"
        && p.value == "exotic.layer"));

    let rt_tp = rt_doc.nodes.get(&text_path_id).expect("rt text path");
    assert_eq!(rt_tp.kind, NodeKind::TextPath);
    assert_eq!(
        rt_tp.text.as_ref().expect("text path text").content,
        "Curved Path Text"
    );
}

#[test]
fn untouched_fig_preserves_verbatim_node_changes_and_videos() {
    let compiler = KiwiFigCompiler::new();
    let orig_zip = read_zip_archive(KITCHEN_SINK_FIG_BYTES).expect("read kitchen_sink zip");
    let video_path = "videos/deadbeef00112233445566778899aabbccddeeff";
    let video_bytes = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec();

    let mut augmented_entries = BTreeMap::new();
    for (k, v) in &orig_zip {
        augmented_entries.insert(
            k.clone(),
            ZipWriteEntry {
                data: v.clone(),
                deflate: k == "canvas.fig" || k == "meta.json",
            },
        );
    }
    augmented_entries.insert(
        video_path.to_owned(),
        ZipWriteEntry {
            data: video_bytes.clone(),
            deflate: false,
        },
    );
    let augmented_fig = write_zip_archive(&augmented_entries).expect("write augmented fig");

    let (doc, assets) = compiler
        .import_fig(&augmented_fig)
        .expect("import kitchen_sink with video");
    let preserved = doc.preserved.as_ref().expect("preserved data");
    assert!(!preserved.wire_store.is_empty());
    assert!(preserved.has_any_wire_records());
    assert!(preserved.wire_node_count() > 0);
    assert_eq!(preserved.wire_store.data_sha256.len(), 64);
    assert!(
        preserved
            .derived_text
            .values()
            .all(|dt| !dt.raw_kiwi_bytes.is_empty())
    );
    let schema = decode_binary_schema(&preserved.schema_blob).expect("decode preserved schema");
    let reader_budget = RequestMemoryBudget::default();
    let reader = WireStoreReader::open(
        &schema,
        &preserved.wire_store,
        &reader_budget,
        &DesignLimits::default(),
    )
    .expect("open preserved CompactWireStore");
    assert_eq!(
        reader.raw_bytes().len(),
        preserved.wire_store.message_uncompressed_len as usize
    );
    drop(reader);
    assert_eq!(reader_budget.current_bytes(), 0);
    assert!(!preserved.baseline_node_digests.is_empty());
    assert!(!preserved.baseline_collection_digests.is_empty());
    assert!(!preserved.baseline_variable_digests.is_empty());
    assert!(!preserved.baseline_style_digests.is_empty());
    assert!(preserved.preserved_videos.contains_key(video_path));

    let compiled = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile untouched kitchen_sink");

    let (orig_ncs, orig_blobs) = decode_fig_message_parts(&augmented_fig);
    let (comp_ncs, comp_blobs) = decode_fig_message_parts(&compiled);
    assert_eq!(orig_ncs.len(), comp_ncs.len());
    for (guid, orig_json) in &orig_ncs {
        let comp_json = comp_ncs
            .get(guid)
            .unwrap_or_else(|| panic!("missing compiled NodeChange for guid {guid:?}"));
        assert_eq!(
            comp_json, orig_json,
            "untouched NodeChange {guid:?} drifted from original wire payload"
        );
    }
    assert_eq!(comp_blobs, orig_blobs);

    let vec_nc = comp_ncs
        .values()
        .flatten()
        .find(|nc| nc.get("name").and_then(serde_json::Value::as_str) == Some("cubic-vector"))
        .expect("cubic-vector NodeChange");
    let norm_size = vec_nc
        .get("vectorData")
        .and_then(|vd| vd.get("normalizedSize"))
        .expect("vectorData.normalizedSize");
    assert_eq!(
        norm_size.get("x").and_then(serde_json::Value::as_f64),
        Some(160.0)
    );
    assert_eq!(
        norm_size.get("y").and_then(serde_json::Value::as_f64),
        Some(140.0)
    );

    let comp_zip = read_zip_archive(&compiled).expect("read compiled zip");
    assert_eq!(comp_zip.get(video_path), Some(&video_bytes));
}

#[test]
fn unprojected_removed_and_internal_canvas_records_survive_without_resurrecting_deleted_nodes() {
    let compiler = KiwiFigCompiler::new();
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let make_guid = |s: u32, l: u32| {
        KiwiValue::Object(BTreeMap::from([
            ("sessionID".to_owned(), KiwiValue::Uint(s)),
            ("localID".to_owned(), KiwiValue::Uint(l)),
        ]))
    };
    let make_pi = |s: u32, l: u32, pos: &str| {
        KiwiValue::Object(BTreeMap::from([
            ("guid".to_owned(), make_guid(s, l)),
            ("position".to_owned(), KiwiValue::String(pos.to_owned())),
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
        ("parentIndex".to_owned(), make_pi(0, 0, "!")),
    ]));
    let holder_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 5)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("FRAME")),
        (
            "name".to_owned(),
            KiwiValue::String("HolderFrame".to_owned()),
        ),
        ("parentIndex".to_owned(), make_pi(1, 1, "#")),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(100.0)),
                ("y".to_owned(), KiwiValue::Float(100.0)),
            ])),
        ),
    ]));
    // CREATED -> REMOVED -> CREATED on GUID (1, 2): must project ONCE under HolderFrame, preserving all 3 wire records.
    let keep_old_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 2)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("KeepRectOld".to_owned()),
        ),
        ("parentIndex".to_owned(), make_pi(1, 1, "!")),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(50.0)),
                ("y".to_owned(), KiwiValue::Float(50.0)),
            ])),
        ),
    ]));
    let keep_mid_removed_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 2)),
        ("phase".to_owned(), KiwiValue::enum_named("REMOVED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("KeepRectMidRemoved".to_owned()),
        ),
    ]));
    let keep_final_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 2)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("KeepRectFinal".to_owned()),
        ),
        ("parentIndex".to_owned(), make_pi(1, 5, "!")),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(60.0)),
                ("y".to_owned(), KiwiValue::Float(60.0)),
            ])),
        ),
    ]));
    // Terminal CREATED -> REMOVED on GUID (1, 4): must NOT project into doc.nodes/children, while both wire records survive.
    let terminal_created_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 4)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("TerminalRemovedRect".to_owned()),
        ),
        ("parentIndex".to_owned(), make_pi(1, 1, "$")),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(30.0)),
                ("y".to_owned(), KiwiValue::Float(30.0)),
            ])),
        ),
    ]));
    let terminal_removed_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 4)),
        ("phase".to_owned(), KiwiValue::enum_named("REMOVED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("TerminalRemovedRect".to_owned()),
        ),
    ]));
    let delete_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 3)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("DeleteRect".to_owned()),
        ),
        ("parentIndex".to_owned(), make_pi(1, 1, "\"")),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(40.0)),
                ("y".to_owned(), KiwiValue::Float(40.0)),
            ])),
        ),
    ]));
    let internal_canvas_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(0, 1)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("CANVAS")),
        (
            "name".to_owned(),
            KiwiValue::String("Internal Only Canvas".to_owned()),
        ),
        ("internalOnly".to_owned(), KiwiValue::Bool(true)),
        ("parentIndex".to_owned(), make_pi(0, 0, "#")),
    ]));
    let removed_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(9, 100)),
        ("phase".to_owned(), KiwiValue::enum_named("REMOVED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("DeletedTombstone".to_owned()),
        ),
    ]));
    let internal_sticky_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(9, 101)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("STICKY")),
        (
            "name".to_owned(),
            KiwiValue::String("InternalSticky".to_owned()),
        ),
        ("parentIndex".to_owned(), make_pi(0, 1, "!")),
    ]));

    let msg = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID".to_owned(), KiwiValue::Uint(0)),
        ("ackID".to_owned(), KiwiValue::Uint(0)),
        (
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![
                doc_nc,
                page_nc,
                holder_nc,
                keep_old_nc,
                keep_mid_removed_nc,
                keep_final_nc,
                terminal_created_nc,
                terminal_removed_nc,
                delete_nc,
                internal_canvas_nc,
                removed_nc,
                internal_sticky_nc,
            ]),
        ),
    ]));
    let data = encode_message(schema, "Message", &msg).expect("encode msg");
    let container = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("encode container");

    let (mut doc, assets) = compiler.import_fig(&container).expect("import");

    // Verify CREATED -> REMOVED -> CREATED projects ONCE under HolderFrame (never under Page 1 or duplicated).
    let keep_nodes: Vec<&NodeRecord> = doc
        .nodes
        .values()
        .filter(|n| n.wire_guid == Some(WireGuid::new(1, 2)))
        .collect();
    assert_eq!(keep_nodes.len(), 1);
    assert_eq!(keep_nodes[0].name, "KeepRectFinal");
    let keep_id = keep_nodes[0].id.clone();
    let holder_node = doc
        .nodes
        .values()
        .find(|n| n.name == "HolderFrame")
        .expect("HolderFrame");
    assert_eq!(holder_node.children, vec![keep_id.clone()]);
    assert!(
        !doc.pages[0].root_children.contains(&keep_id),
        "re-created GUID must not remain under its old parent"
    );

    // Verify terminal CREATED -> REMOVED is NOT projected into doc.nodes or children.
    assert!(
        !doc.nodes
            .values()
            .any(|n| n.wire_guid == Some(WireGuid::new(1, 4))),
        "terminal CREATED -> REMOVED GUID must not be projected into doc.nodes"
    );

    let untouched = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile untouched");
    let (untouched_ncs, _) = decode_fig_message_parts(&untouched);
    assert_eq!(
        untouched_ncs.get(&(1, 2)).map(Vec::len),
        Some(3),
        "CREATED -> REMOVED -> CREATED wire records must all survive untouched round-trip"
    );
    assert_eq!(
        untouched_ncs[&(1, 2)][0]
            .get("phase")
            .and_then(serde_json::Value::as_str),
        Some("CREATED")
    );
    assert_eq!(
        untouched_ncs[&(1, 2)][1]
            .get("phase")
            .and_then(serde_json::Value::as_str),
        Some("REMOVED")
    );
    assert_eq!(
        untouched_ncs[&(1, 2)][2]
            .get("phase")
            .and_then(serde_json::Value::as_str),
        Some("CREATED")
    );
    assert_eq!(
        untouched_ncs.get(&(1, 4)).map(Vec::len),
        Some(2),
        "terminal CREATED -> REMOVED wire records must both survive untouched round-trip"
    );
    assert_eq!(
        untouched_ncs[&(1, 4)][0]
            .get("phase")
            .and_then(serde_json::Value::as_str),
        Some("CREATED")
    );
    assert_eq!(
        untouched_ncs[&(1, 4)][1]
            .get("phase")
            .and_then(serde_json::Value::as_str),
        Some("REMOVED")
    );
    assert_eq!(
        untouched_ncs
            .get(&(9, 100))
            .and_then(|list| list.first())
            .and_then(|v| v.get("phase"))
            .and_then(serde_json::Value::as_str),
        Some("REMOVED"),
        "REMOVED tombstone must survive untouched round-trip"
    );
    assert_eq!(
        untouched_ncs
            .get(&(9, 101))
            .and_then(|list| list.first())
            .and_then(|v| v.get("type"))
            .and_then(serde_json::Value::as_str),
        Some("STICKY"),
        "unrecognized internal-canvas child must survive untouched round-trip"
    );

    // Explicitly delete projected scene node DeleteRect; it must NOT be resurrected.
    let del_id = doc
        .nodes
        .values()
        .find(|n| n.name == "DeleteRect")
        .expect("DeleteRect")
        .id
        .clone();
    doc.nodes.remove(&del_id);
    for p in &mut doc.pages {
        p.root_children.retain(|id| id != &del_id);
    }
    let after_delete = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile after delete");
    let (after_delete_ncs, _) = decode_fig_message_parts(&after_delete);
    assert!(
        !after_delete_ncs.contains_key(&(1, 3)),
        "explicitly deleted projected scene node must never be resurrected"
    );
    assert_eq!(after_delete_ncs.get(&(1, 2)).map(Vec::len), Some(3));
    assert_eq!(after_delete_ncs.get(&(1, 4)).map(Vec::len), Some(2));
    assert!(after_delete_ncs.contains_key(&(9, 100)));
    assert!(after_delete_ncs.contains_key(&(9, 101)));
}

#[test]
fn compact_wire_store_raw_field_derived_text_and_extra_blobs_roundtrip() {
    let compiler = KiwiFigCompiler::new();
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let budget = RequestMemoryBudget::default();

    let page_id = NodeId::new("page-compact");
    let rect_id = NodeId::new("rect.overlay");
    let text_id = NodeId::new("text.derived");
    let rect_guid = WireGuid::new(5, 1);
    let text_guid = WireGuid::new(5, 2);

    let es_field = schema
        .field_of("NodeChange", "exportSettings")
        .expect("exportSettings field");
    let es_val = KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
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
    let (es_bytes, es_res) =
        encode_field_with_budget(schema, es_field, &es_val, &budget).expect("encode field");
    drop(es_res);

    let dt_val = KiwiValue::Object(BTreeMap::from([(
        "glyphs".to_owned(),
        KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
            ("commandsBlob".to_owned(), KiwiValue::Uint(0)),
            (
                "position".to_owned(),
                KiwiValue::Object(BTreeMap::from([
                    ("x".to_owned(), KiwiValue::Float(0.0)),
                    ("y".to_owned(), KiwiValue::Float(12.0)),
                ])),
            ),
            ("fontSize".to_owned(), KiwiValue::Float(16.0)),
            ("firstCharacter".to_owned(), KiwiValue::Uint(0)),
            ("rotation".to_owned(), KiwiValue::Float(0.0)),
        ]))]),
    )]));
    let dt_bytes =
        encode_message(schema, "DerivedTextData", &dt_val).expect("encode DerivedTextData");
    let blob_payload = b"extra-glyph-blob";

    let mut preserved = PreservedFigData::default();
    preserved.node_unmodeled_fields.insert(
        rect_guid,
        BTreeMap::from([(
            "exportSettings".to_owned(),
            RawWireField {
                kiwi_bytes: es_bytes,
            },
        )]),
    );
    preserved.derived_text.insert(
        text_guid,
        DerivedTextData {
            glyphs: vec![DerivedTextGlyph {
                commands_blob: 0,
                position_x: Some(0.0),
                position_y: Some(12.0),
                rotation: 0.0,
                font_size: 16.0,
                first_character: Some(0),
            }],
            glyph_blobs: vec![0],
            raw_kiwi_bytes: dt_bytes,
            truncation_start_index: None,
        },
    );
    preserved.extra_blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: sha256_hex(blob_payload),
            bytes_b64: BASE64_STANDARD.encode(blob_payload),
        },
    );

    let mut doc = AkDesignDocument {
        name: "Compact Preserved".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            root_children: vec![rect_id.clone(), text_id.clone()],
        }],
        preserved: Some(preserved.into()),
        ..Default::default()
    };
    doc.nodes.insert(
        rect_id.clone(),
        NodeRecord {
            id: rect_id,
            source_id: Some(SourceId::new("rect.overlay").expect("sid")),
            wire_guid: Some(rect_guid),
            parent: Some(page_id.clone()),
            kind: NodeKind::Rectangle,
            name: "OverlayRect".to_owned(),
            width: 80.0,
            height: 40.0,
            ..Default::default()
        },
    );
    doc.nodes.insert(
        text_id.clone(),
        NodeRecord {
            id: text_id,
            source_id: Some(SourceId::new("text.derived").expect("sid")),
            wire_guid: Some(text_guid),
            parent: Some(page_id),
            kind: NodeKind::Text,
            name: "DerivedText".to_owned(),
            width: 120.0,
            height: 24.0,
            text: Some(TextData {
                content: "Hello".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );

    let fig = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile compact preserved doc");
    let (wire_ncs, wire_blobs) = decode_fig_message_parts(&fig);
    let wire_rect = wire_ncs[&(rect_guid.session_id, rect_guid.local_id)]
        .last()
        .expect("wire rect");
    assert_eq!(wire_rect["exportSettings"][0]["suffix"], "@2x");
    assert_eq!(wire_rect["exportSettings"][0]["imageType"], "PNG");
    assert_eq!(
        wire_blobs.first().map(Vec::as_slice),
        Some(&blob_payload[..])
    );

    let (rt_doc, _) = compiler.import_fig(&fig).expect("reimport compact doc");
    let rt_preserved = rt_doc.preserved.as_ref().expect("reimported preserved");
    assert!(!rt_preserved.wire_store.is_empty());
    assert!(rt_preserved.has_blob(0));
    let rt_dt = rt_preserved
        .derived_text
        .get(&text_guid)
        .expect("reimported DerivedTextData");
    assert_eq!(rt_dt.glyph_blobs, vec![0]);
    assert!(!rt_dt.raw_kiwi_bytes.is_empty());

    let rt_schema =
        decode_binary_schema(&rt_preserved.schema_blob).expect("decode reimported schema");
    let rd_budget = RequestMemoryBudget::default();
    let rd = WireStoreReader::open(
        &rt_schema,
        &rt_preserved.wire_store,
        &rd_budget,
        &DesignLimits::default(),
    )
    .expect("open reimported wire_store");
    assert_eq!(
        rd.blob_payload(&rt_preserved.wire_store, 0)
            .expect("blob payload 0"),
        Some(&blob_payload[..])
    );
    drop(rd);
    assert_eq!(rd_budget.current_bytes(), 0);
}
