use std::collections::BTreeMap;

use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{
    AkDesignDocument, AssetStore, AutoLayout, BlendMode, ColorRgba, CompactWireStore,
    GridPlacement, GridTrack, LayoutMode, NodeId, NodeKind, NodeRecord, PageMeta, Paint, PaintKind,
    PluginDataRecord, PreservedFigData, SourceId, WireGuid,
};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiFigCompiler, KiwiValue, decode_binary_schema,
    decode_fig_container, decode_message, encode_fig_container, encode_message, read_zip_archive,
    try_default_fig_schema,
};
use akort_design::traits::FigCompiler;

use crate::common::schema_with_shared_plugin_data;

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

#[test]
fn editing_grid_parent_preserves_untouched_child_placement() {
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
    let make_track_pos = |s: u32, l: u32, pos: &str| {
        KiwiValue::Object(BTreeMap::from([
            ("id".to_owned(), make_guid(s, l)),
            ("position".to_owned(), KiwiValue::String(pos.to_owned())),
        ]))
    };
    let make_track_sizing = |s: u32, l: u32, kind: &str, val: f32| {
        let f = KiwiValue::Object(BTreeMap::from([
            ("type".to_owned(), KiwiValue::enum_named(kind)),
            ("value".to_owned(), KiwiValue::Float(val)),
        ]));
        KiwiValue::Object(BTreeMap::from([
            ("id".to_owned(), make_guid(s, l)),
            (
                "trackSize".to_owned(),
                KiwiValue::Object(BTreeMap::from([
                    ("minSizing".to_owned(), f.clone()),
                    ("maxSizing".to_owned(), f),
                ])),
            ),
        ]))
    };

    // Seed foreign non-deterministic track GUIDs (77:101..103 cols, 77:201..202 rows).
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
    let grid_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 10)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("FRAME")),
        (
            "name".to_owned(),
            KiwiValue::String("GridParent".to_owned()),
        ),
        ("parentIndex".to_owned(), make_pi(1, 1, "!")),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(400.0)),
                ("y".to_owned(), KiwiValue::Float(200.0)),
            ])),
        ),
        ("stackMode".to_owned(), KiwiValue::enum_named("GRID")),
        ("gridColumnGap".to_owned(), KiwiValue::Float(8.0)),
        ("gridRowGap".to_owned(), KiwiValue::Float(8.0)),
        (
            "gridColumns".to_owned(),
            KiwiValue::Object(BTreeMap::from([(
                "entries".to_owned(),
                KiwiValue::Array(vec![
                    make_track_pos(77, 101, "!"),
                    make_track_pos(77, 102, "\""),
                    make_track_pos(77, 103, "#"),
                ]),
            )])),
        ),
        (
            "gridColumnsSizing".to_owned(),
            KiwiValue::Object(BTreeMap::from([(
                "entries".to_owned(),
                KiwiValue::Array(vec![
                    make_track_sizing(77, 101, "FIXED", 100.0),
                    make_track_sizing(77, 102, "FLEX", 1.0),
                ]),
            )])),
        ),
        (
            "gridRows".to_owned(),
            KiwiValue::Object(BTreeMap::from([(
                "entries".to_owned(),
                KiwiValue::Array(vec![
                    make_track_pos(77, 201, "!"),
                    make_track_pos(77, 202, "\""),
                ]),
            )])),
        ),
        (
            "gridRowsSizing".to_owned(),
            KiwiValue::Object(BTreeMap::from([(
                "entries".to_owned(),
                KiwiValue::Array(vec![
                    make_track_sizing(77, 201, "FIXED", 60.0),
                    make_track_sizing(77, 202, "FLEX", 1.0),
                ]),
            )])),
        ),
    ]));
    let child_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 11)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        ("name".to_owned(), KiwiValue::String("GridChild".to_owned())),
        ("parentIndex".to_owned(), make_pi(1, 10, "!")),
        (
            "size".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("x".to_owned(), KiwiValue::Float(80.0)),
                ("y".to_owned(), KiwiValue::Float(50.0)),
            ])),
        ),
        ("gridRowSpan".to_owned(), KiwiValue::Uint(1)),
        ("gridColumnSpan".to_owned(), KiwiValue::Uint(1)),
        ("gridRowAnchor".to_owned(), make_guid(77, 202)),
        ("gridColumnAnchor".to_owned(), make_guid(77, 103)),
    ]));
    let msg = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID".to_owned(), KiwiValue::Uint(0)),
        ("ackID".to_owned(), KiwiValue::Uint(0)),
        (
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![doc_nc, page_nc, grid_nc, child_nc]),
        ),
    ]));
    let data = encode_message(schema, "Message", &msg).expect("encode grid msg");
    let fig1 = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("encode grid container");

    let (mut rt1, _) = compiler.import_fig(&fig1).expect("import foreign grid");
    let grid_id = rt1
        .nodes
        .values()
        .find(|n| n.name == "GridParent")
        .expect("GridParent")
        .id
        .clone();
    let item_id = rt1
        .nodes
        .values()
        .find(|n| n.name == "GridChild")
        .expect("GridChild")
        .id
        .clone();
    assert_eq!(
        rt1.nodes[&item_id].grid_placement,
        Some(GridPlacement {
            row: Some(2),
            col: Some(3),
            row_span: 1,
            col_span: 1,
            ..GridPlacement::default()
        })
    );

    // Edit Grid parent (gap, fill, add 4th column) while leaving GridChild completely untouched.
    {
        let grid = rt1.nodes.get_mut(&grid_id).expect("grid");
        grid.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.9, 0.9, 0.9, 1.0),
                token_ref: None,
            },
        });
        let al = grid.auto_layout.as_mut().expect("al");
        al.gap = 24.0;
        al.grid_columns.push(GridTrack::Fr(2.0));
    }

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("recompile after grid parent edit");
    let wire_ncs2 = decode_fig_node_changes(&fig2);
    let wire_grid = wire_ncs2[&(1, 10)].last().expect("wire GridParent");
    let col_entries = wire_grid
        .field("gridColumns")
        .and_then(|gc| gc.field("entries"))
        .and_then(KiwiValue::as_array)
        .expect("gridColumns entries");
    assert_eq!(col_entries.len(), 4);
    assert_eq!(
        col_entries[0]
            .field("id")
            .and_then(|id| id.field("sessionID"))
            .and_then(KiwiValue::as_u32),
        Some(77)
    );
    assert_eq!(
        col_entries[0]
            .field("id")
            .and_then(|id| id.field("localID"))
            .and_then(KiwiValue::as_u32),
        Some(101)
    );
    assert_eq!(
        col_entries[2]
            .field("id")
            .and_then(|id| id.field("sessionID"))
            .and_then(KiwiValue::as_u32),
        Some(77)
    );
    assert_eq!(
        col_entries[2]
            .field("id")
            .and_then(|id| id.field("localID"))
            .and_then(KiwiValue::as_u32),
        Some(103)
    );

    let (rt2, _) = compiler
        .import_fig(&fig2)
        .expect("reimport after grid parent edit");
    let rt2_al = rt2.nodes[&grid_id].auto_layout.as_ref().expect("al");
    assert!((rt2_al.gap - 24.0).abs() < 1e-3);
    assert_eq!(rt2_al.grid_columns.len(), 4);
    assert_eq!(
        rt2.nodes[&item_id].grid_placement,
        Some(GridPlacement {
            row: Some(2),
            col: Some(3),
            row_span: 1,
            col_span: 1,
            ..GridPlacement::default()
        }),
        "editing Grid parent with foreign track GUIDs must preserve untouched child placement"
    );

    // Also prove raw-reused child anchor reconciliation when moved to a new Grid parent with fresh track GUIDs.
    let mut rt1_reconcile = rt1.clone();
    let grid2_id = NodeId::new("grid.parent2");
    let page_actual_id = rt1_reconcile.pages[0].id.clone();
    rt1_reconcile.pages[0].root_children.push(grid2_id.clone());
    rt1_reconcile
        .nodes
        .get_mut(&grid_id)
        .expect("grid")
        .children
        .clear();
    rt1_reconcile.nodes.get_mut(&item_id).expect("item").parent = Some(grid2_id.clone());
    rt1_reconcile.nodes.insert(
        grid2_id.clone(),
        NodeRecord {
            id: grid2_id.clone(),
            source_id: Some(SourceId::new("grid.parent2").expect("sid")),
            parent: Some(page_actual_id),
            children: vec![item_id.clone()],
            kind: NodeKind::Frame,
            name: "GridParent2".to_owned(),
            width: 400.0,
            height: 200.0,
            auto_layout: Some(AutoLayout {
                mode: LayoutMode::Grid,
                gap: 10.0,
                counter_axis_spacing: Some(10.0),
                grid_columns: vec![GridTrack::Fixed(100.0), GridTrack::Fr(1.0), GridTrack::Auto],
                grid_rows: vec![GridTrack::Fixed(60.0), GridTrack::Fr(1.0)],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let fig3 = compiler
        .compile_fig(&rt1_reconcile, &AssetStore::new(), None)
        .expect("recompile with untouched child moved to fresh Grid parent");
    let (rt3, _) = compiler
        .import_fig(&fig3)
        .expect("reimport after anchor reconciliation");
    assert_eq!(
        rt3.nodes[&item_id].grid_placement,
        Some(GridPlacement {
            row: Some(2),
            col: Some(3),
            row_span: 1,
            col_span: 1,
            ..GridPlacement::default()
        }),
        "untouched child anchor must reconcile to parent's newly emitted track GUIDs"
    );
}

#[test]
fn foreign_plugin_data_with_shared_prefix_keeps_exact_order_across_edits() {
    let compiler = KiwiFigCompiler::new();
    let (_, ext_schema_raw) = schema_with_shared_plugin_data();
    let page_guid = WireGuid::new(1, 1);
    let rect_guid = WireGuid::new(1, 2);
    let page_id = NodeId::new("page-order");
    let rect_sid = SourceId::new("card.order").expect("sid");
    let rect_id = NodeId::from(rect_sid.clone());

    let expected_foreign = vec![
        PluginDataRecord {
            plugin_id: "com.z.first".to_owned(),
            key: "z".to_owned(),
            value: "1".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "shared_plugin_data_zeta".to_owned(),
            key: "k2".to_owned(),
            value: "v2".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "com.a.middle".to_owned(),
            key: "m".to_owned(),
            value: "2".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "shared_plugin_data_alpha".to_owned(),
            key: "k1".to_owned(),
            value: "v1".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "com.m.last".to_owned(),
            key: "a".to_owned(),
            value: "3".to_owned(),
        },
    ];

    for schema_blob in [Vec::new(), ext_schema_raw] {
        let mut preserved = PreservedFigData {
            schema_blob,
            ..PreservedFigData::default()
        };
        preserved.source_to_wire.insert(page_id.clone(), page_guid);
        preserved.source_to_wire.insert(rect_id.clone(), rect_guid);
        preserved
            .plugin_data
            .insert(rect_guid, expected_foreign.clone());

        let mut doc = AkDesignDocument {
            name: "Mixed Plugin Order".to_owned(),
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
                source_id: Some(rect_sid.clone()),
                wire_guid: Some(rect_guid),
                parent: Some(page_id.clone()),
                kind: NodeKind::Rectangle,
                name: "MixedCard".to_owned(),
                width: 100.0,
                height: 60.0,
                ..Default::default()
            },
        );

        let fig1 = compiler
            .compile_fig(&doc, &AssetStore::new(), None)
            .expect("compile mixed pluginData");
        let (mut rt1, _) = compiler.import_fig(&fig1).expect("import mixed pluginData");
        let p1 = rt1.preserved.as_ref().expect("preserved 1");
        assert!(!p1.shared_plugin_data.contains_key(&rect_guid));
        let rt1_foreign: Vec<PluginDataRecord> = p1.plugin_data[&rect_guid]
            .iter()
            .filter(|r| r.plugin_id != "akort.design")
            .cloned()
            .collect();
        assert_eq!(rt1_foreign, expected_foreign);

        {
            let rect = rt1.nodes.get_mut(&rect_id).expect("rect");
            rect.width = 210.0;
            rect.name = "EditedMixedCard".to_owned();
        }
        let fig2 = compiler
            .compile_fig(&rt1, &AssetStore::new(), None)
            .expect("compile edited mixed pluginData");
        let wire_ncs = decode_fig_node_changes(&fig2);
        let wire_rect = wire_ncs[&(rect_guid.session_id, rect_guid.local_id)]
            .last()
            .expect("wire rect");
        assert!(
            wire_rect.field("sharedPluginData").is_none(),
            "foreign shared_plugin_data_* pluginData must not be moved to sharedPluginData"
        );
        let wire_foreign: Vec<PluginDataRecord> = wire_rect
            .field("pluginData")
            .and_then(KiwiValue::as_array)
            .expect("wire pluginData")
            .iter()
            .filter(|item| {
                item.field("pluginID").and_then(KiwiValue::as_str) != Some("akort.design")
            })
            .map(|item| PluginDataRecord {
                plugin_id: item
                    .field("pluginID")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                key: item
                    .field("key")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                value: item
                    .field("value")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
            .collect();
        assert_eq!(wire_foreign, expected_foreign);

        let (rt2, _) = compiler
            .import_fig(&fig2)
            .expect("reimport edited mixed pluginData");
        let p2 = rt2.preserved.as_ref().expect("preserved 2");
        assert!(!p2.shared_plugin_data.contains_key(&rect_guid));
        let rt2_foreign: Vec<PluginDataRecord> = p2.plugin_data[&rect_guid]
            .iter()
            .filter(|r| r.plugin_id != "akort.design")
            .cloned()
            .collect();
        assert_eq!(rt2_foreign, expected_foreign);
    }
}

#[test]
fn plugin_data_shared_prefix_and_native_shared_plugin_data_coexist_without_overwrite() {
    let compiler = KiwiFigCompiler::new();
    let (ext_schema, ext_schema_raw) = schema_with_shared_plugin_data();
    let rect_guid = WireGuid::new(1, 2);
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
        (
            "name".to_owned(),
            KiwiValue::String("CoexistRect".to_owned()),
        ),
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
                ("x".to_owned(), KiwiValue::Float(80.0)),
                ("y".to_owned(), KiwiValue::Float(40.0)),
            ])),
        ),
        (
            "pluginData".to_owned(),
            KiwiValue::Array(vec![
                KiwiValue::Object(BTreeMap::from([
                    (
                        "pluginID".to_owned(),
                        KiwiValue::String("com.before".to_owned()),
                    ),
                    ("key".to_owned(), KiwiValue::String("b".to_owned())),
                    ("value".to_owned(), KiwiValue::String("1".to_owned())),
                ])),
                KiwiValue::Object(BTreeMap::from([
                    (
                        "pluginID".to_owned(),
                        KiwiValue::String("shared_plugin_data_ns".to_owned()),
                    ),
                    ("key".to_owned(), KiwiValue::String("k".to_owned())),
                    (
                        "value".to_owned(),
                        KiwiValue::String("from_plugin".to_owned()),
                    ),
                ])),
                KiwiValue::Object(BTreeMap::from([
                    (
                        "pluginID".to_owned(),
                        KiwiValue::String("com.after".to_owned()),
                    ),
                    ("key".to_owned(), KiwiValue::String("a".to_owned())),
                    ("value".to_owned(), KiwiValue::String("2".to_owned())),
                ])),
            ]),
        ),
        (
            "sharedPluginData".to_owned(),
            KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
                ("namespace".to_owned(), KiwiValue::String("ns".to_owned())),
                ("key".to_owned(), KiwiValue::String("k".to_owned())),
                (
                    "value".to_owned(),
                    KiwiValue::String("from_shared".to_owned()),
                ),
            ]))]),
        ),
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
    let data = encode_message(&ext_schema, "Message", &msg).expect("encode coexist msg");
    let container = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        &ext_schema_raw,
        &data,
    )
    .expect("encode coexist container");

    let expected_plugins = vec![
        PluginDataRecord {
            plugin_id: "com.before".to_owned(),
            key: "b".to_owned(),
            value: "1".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "shared_plugin_data_ns".to_owned(),
            key: "k".to_owned(),
            value: "from_plugin".to_owned(),
        },
        PluginDataRecord {
            plugin_id: "com.after".to_owned(),
            key: "a".to_owned(),
            value: "2".to_owned(),
        },
    ];

    let (mut doc, assets) = compiler
        .import_fig(&container)
        .expect("import coexist container");
    let p1 = doc.preserved.as_ref().expect("preserved 1");
    assert_eq!(p1.plugin_data[&rect_guid], expected_plugins);
    assert_eq!(p1.shared_plugin_data[&rect_guid]["ns"]["k"], "from_shared");

    let rect_id = doc
        .nodes
        .values()
        .find(|n| n.name == "CoexistRect")
        .expect("CoexistRect")
        .id
        .clone();
    doc.nodes.get_mut(&rect_id).expect("rect").width = 180.0;
    let recompiled = compiler
        .compile_fig(&doc, &assets, None)
        .expect("recompile coexist after edit");
    let (rt, _) = compiler.import_fig(&recompiled).expect("reimport coexist");
    let p2 = rt.preserved.as_ref().expect("preserved 2");
    let rt_foreign: Vec<PluginDataRecord> = p2.plugin_data[&rect_guid]
        .iter()
        .filter(|r| r.plugin_id != "akort.design")
        .cloned()
        .collect();
    assert_eq!(rt_foreign, expected_plugins);
    assert_eq!(p2.shared_plugin_data[&rect_guid]["ns"]["k"], "from_shared");

    // Fallback into a schema lacking sharedPluginData must append non-colliding entries without reordering or overwriting.
    let mut fallback_doc = doc.clone();
    let fb_preserved = fallback_doc.preserved.as_mut().expect("fb preserved");
    fb_preserved.schema_blob.clear();
    // Clear ext_schema-encoded wire_store so compile_fig targets try_default_fig_schema().
    fb_preserved.wire_store = CompactWireStore::default();
    fb_preserved
        .shared_plugin_data
        .entry(rect_guid)
        .or_default()
        .entry("ns2".to_owned())
        .or_default()
        .insert("k2".to_owned(), "fallback_val".to_owned());
    fallback_doc.nodes.get_mut(&rect_id).expect("rect").width = 195.0;
    let fallback_fig = compiler
        .compile_fig(&fallback_doc, &assets, None)
        .expect("compile fallback");
    let fb_wire = decode_fig_node_changes(&fallback_fig);
    let fb_rect = fb_wire[&(rect_guid.session_id, rect_guid.local_id)]
        .last()
        .expect("fb rect");
    let fb_foreign: Vec<PluginDataRecord> = fb_rect
        .field("pluginData")
        .and_then(KiwiValue::as_array)
        .expect("fb pluginData")
        .iter()
        .filter(|item| item.field("pluginID").and_then(KiwiValue::as_str) != Some("akort.design"))
        .map(|item| PluginDataRecord {
            plugin_id: item
                .field("pluginID")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned(),
            key: item
                .field("key")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned(),
            value: item
                .field("value")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned(),
        })
        .collect();
    let mut expected_fallback = expected_plugins;
    expected_fallback.push(PluginDataRecord {
        plugin_id: "shared_plugin_data_ns2".to_owned(),
        key: "k2".to_owned(),
        value: "fallback_val".to_owned(),
    });
    assert_eq!(fb_foreign, expected_fallback);
}
