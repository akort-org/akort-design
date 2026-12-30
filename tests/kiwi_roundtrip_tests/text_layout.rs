use std::collections::{BTreeMap, BTreeSet};

use cosmic_text::skrifa::{FontRef, MetadataProvider};

use akort_design::fixtures::{INTER_FONT_TTF, KIWI_SCHEMA_BIN};
use akort_design::ir::{
    AkDesignDocument, Align, AssetStore, AutoLayout, CompiledGeometry, FontFaceData, FontSpec,
    LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, PositionedGlyph,
    PreparedRenderData, ShapedGlyphRun, ShapedText, SourceId, TextData, TextMetrics, TextStyle,
};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiFigCompiler, KiwiValue, ZipWriteEntry,
    decode_binary_schema, decode_commands_blob, decode_fig_container, decode_message,
    decode_message_exact, encode_fig_container, encode_message, read_zip_archive,
    try_default_fig_schema, write_zip_archive,
};
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::{FigCompiler, TextShaper};

#[test]
fn prepared_render_data_emits_derived_text_for_invalidated_nodes() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-1");
    let text_sid = SourceId::new("hero.title").expect("sid");
    let text_id = NodeId::from(text_sid.clone());

    let mut doc = AkDesignDocument {
        name: "Prepared Text".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![text_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        text_id.clone(),
        NodeRecord {
            id: text_id.clone(),
            source_id: Some(text_sid.clone()),
            parent: Some(page_id),
            kind: NodeKind::Text,
            name: "Hero".to_owned(),
            width: 100.0,
            height: 20.0,
            text: Some(TextData {
                content: "Hi 👋".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );

    let font_ref = FontRef::from_index(INTER_FONT_TTF, 0).expect("parse embedded Inter font");
    let charmap = font_ref.charmap();
    let h_gid = charmap.map('H').expect("H glyph").to_u32() as u16;
    let i_gid = charmap.map('i').expect("i glyph").to_u32() as u16;
    let bang_gid = charmap.map('!').expect("! glyph").to_u32() as u16;

    let mut prepared = PreparedRenderData {
        invalidated_nodes: BTreeSet::from([text_id.clone()]),
        ..Default::default()
    };
    prepared.font_faces.insert(
        "inter-regular".to_owned(),
        FontFaceData {
            face_id: "inter-regular".to_owned(),
            family: "Inter".to_owned(),
            face_index: 0,
            bytes: INTER_FONT_TTF.to_vec(),
        },
    );
    let occ = OccurrenceId::from_source(&text_sid);
    prepared.geometries.insert(
        occ.clone(),
        CompiledGeometry {
            node_id: occ,
            layout: LayoutBox {
                x: 24.0,
                y: 48.0,
                width: 180.0,
                height: 28.0,
                render_x: 24.0,
                render_y: 48.0,
                render_width: 180.0,
                render_height: 28.0,
            },
            derived_text: Some(ShapedText {
                metrics: TextMetrics {
                    width: 180.0,
                    height: 28.0,
                    baseline: 18.0,
                    line_count: 1,
                },
                runs: vec![ShapedGlyphRun {
                    font_family: "Inter".to_owned(),
                    font_weight: 400,
                    font_italic: false,
                    font_size: 16.0,
                    face_id: "inter-regular".to_owned(),
                    face_index: 0,
                    line_y: 0.0,
                    is_marker: false,
                    text: "Hi!".to_owned(),
                    x: 0.0,
                    width: 64.0,
                    glyphs: vec![
                        PositionedGlyph {
                            glyph_id: h_gid,
                            x: 0.0,
                            y: 18.0,
                            x_advance: 10.0,
                            cluster: 0,
                        },
                        PositionedGlyph {
                            glyph_id: i_gid,
                            x: 10.0,
                            y: 18.0,
                            x_advance: 5.0,
                            cluster: 1,
                        },
                        PositionedGlyph {
                            glyph_id: bang_gid,
                            x: 15.0,
                            y: 18.0,
                            x_advance: 6.0,
                            cluster: 2,
                        },
                    ],
                }],
                truncated: false,
                cut: None,
                diagnostics: Vec::new(),
                budget_guard: akort_design::limits::ReservationHandle::default(),
            }),
        },
    );

    let fig_bytes = compiler
        .compile_fig(&doc, &AssetStore::new(), Some(&prepared))
        .expect("compile with PreparedRenderData");
    let (rt_doc, _) = compiler.import_fig(&fig_bytes).expect("reimport");
    let rt_node = rt_doc.nodes.get(&text_id).expect("rt text node");
    assert!((rt_node.width - 180.0).abs() < 1e-3);
    assert!((rt_node.height - 28.0).abs() < 1e-3);
    assert!((rt_node.transform.m02 - 24.0).abs() < 1e-3);
    assert!((rt_node.transform.m12 - 48.0).abs() < 1e-3);

    let rt_preserved = rt_doc.preserved.as_ref().expect("rt preserved");
    let guid = rt_node.wire_guid.expect("wire guid");
    let dt_snap = rt_preserved
        .derived_text
        .get(&guid)
        .expect("derived_text snapshot populated from PreparedRenderData");
    assert_eq!(dt_snap.glyph_blobs.len(), 3);
    let dt_schema = if rt_preserved.schema_blob.is_empty() {
        try_default_fig_schema()
            .expect("embedded fig.kiwi.bin schema")
            .clone()
    } else {
        decode_binary_schema(&rt_preserved.schema_blob).expect("decode preserved schema")
    };
    let dt_val = decode_message_exact(&dt_schema, "DerivedTextData", &dt_snap.raw_kiwi_bytes)
        .expect("decode preserved derived_text raw_kiwi_bytes");
    assert!(dt_val.field("baselines").is_some());
    assert!(dt_val.field("fontMetaData").is_some());
}

#[test]
fn regenerated_glyphs_emit_real_vector_outlines_and_deduplicate() {
    let compiler = KiwiFigCompiler::new();
    let shaper = CosmicTextShaper::new();

    let page_id = NodeId::new("page-glyphs");
    let text_sid = SourceId::new("glyph.sample").expect("sid");
    let text_id = NodeId::from(text_sid.clone());
    let text_data = TextData {
        content: "HH O".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 24.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let shaped = shaper
        .shape_text(&text_data, None, None)
        .expect("shape real text");
    let mut prepared = PreparedRenderData {
        invalidated_nodes: BTreeSet::from([text_id.clone()]),
        ..Default::default()
    };
    for run in &shaped.runs {
        if let Some(face) = shaper.font_face(&run.face_id) {
            prepared.font_faces.insert(run.face_id.clone(), face);
        }
    }
    let occ = OccurrenceId::new(text_id.as_str());
    prepared.geometries.insert(
        occ.clone(),
        CompiledGeometry {
            node_id: occ,
            layout: LayoutBox {
                x: 0.0,
                y: 0.0,
                width: shaped.metrics.width,
                height: shaped.metrics.height,
                render_x: 0.0,
                render_y: 0.0,
                render_width: shaped.metrics.width,
                render_height: shaped.metrics.height,
            },
            derived_text: Some(shaped),
        },
    );

    let mut doc = AkDesignDocument {
        name: "Glyph Outlines".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![text_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        text_id.clone(),
        NodeRecord {
            id: text_id,
            source_id: Some(text_sid),
            parent: Some(page_id),
            kind: NodeKind::Text,
            name: "GlyphSample".to_owned(),
            width: 120.0,
            height: 32.0,
            text: Some(text_data),
            ..Default::default()
        },
    );

    let fig_bytes = compiler
        .compile_fig(&doc, &AssetStore::new(), Some(&prepared))
        .expect("compile glyph outlines");
    let zip = read_zip_archive(&fig_bytes).expect("read zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode container");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode msg");
    let blobs: Vec<&[u8]> = msg
        .field("blobs")
        .and_then(KiwiValue::as_array)
        .expect("blobs")
        .iter()
        .map(|b| {
            b.field("bytes")
                .and_then(KiwiValue::as_bytes)
                .unwrap_or(&[])
        })
        .collect();
    let text_nc = msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("ncs")
        .iter()
        .find(|nc| nc.field("name").and_then(KiwiValue::as_str) == Some("GlyphSample"))
        .expect("GlyphSample NC");
    let glyphs = text_nc
        .field("derivedTextData")
        .and_then(|dt| dt.field("glyphs"))
        .and_then(KiwiValue::as_array)
        .expect("glyphs");

    let mut blob_by_char_idx: BTreeMap<u32, u32> = BTreeMap::new();
    for g in glyphs {
        let first_char = g
            .field("firstCharacter")
            .and_then(KiwiValue::as_u32)
            .expect("firstCharacter");
        if let Some(bidx) = g.field("commandsBlob").and_then(KiwiValue::as_u32) {
            let raw = blobs[bidx as usize];
            assert_ne!(raw, &[0_u8], "must never emit empty [0] close-path blob");
            let decoded = decode_commands_blob(raw).expect("valid commands blob");
            assert!(
                decoded.starts_with("M "),
                "expected MoveTo command: {decoded}"
            );
            assert!(
                decoded.contains(" L ") || decoded.contains(" Q ") || decoded.contains(" C "),
                "expected real drawing segments: {decoded}"
            );
            blob_by_char_idx.insert(first_char, bidx);
        }
    }

    // "HH O": char 0 = 'H', char 1 = 'H', char 2 = ' ' (no outline), char 3 = 'O'
    let h0 = *blob_by_char_idx.get(&0).expect("first H glyph outline");
    let h1 = *blob_by_char_idx.get(&1).expect("second H glyph outline");
    let o3 = *blob_by_char_idx.get(&3).expect("O glyph outline");
    assert_eq!(
        h0, h1,
        "repeated identical glyphs must deduplicate to one blob index"
    );
    assert_ne!(h0, o3, "distinct glyphs must emit distinct blob indices");
    assert_ne!(blobs[h0 as usize], blobs[o3 as usize]);
    assert!(
        !blob_by_char_idx.contains_key(&2),
        "space glyph without contours must omit commandsBlob instead of emitting [0]"
    );
}

#[test]
fn editing_text_node_preserves_inline_style_override_image_paint() {
    let compiler = KiwiFigCompiler::new();
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let wire_hash_hex = "0123456789abcdef0123456789abcdef01234567";
    let wire_hash_bytes = hex::decode(wire_hash_hex).expect("hex decode");
    let png_bytes = vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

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
    let distinct_solid_paint = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("SOLID")),
        ("opacity".to_owned(), KiwiValue::Float(0.5)),
        ("visible".to_owned(), KiwiValue::Bool(true)),
        (
            "color".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("r".to_owned(), KiwiValue::Float(0.9)),
                ("g".to_owned(), KiwiValue::Float(0.1)),
                ("b".to_owned(), KiwiValue::Float(0.1)),
                ("a".to_owned(), KiwiValue::Float(1.0)),
            ])),
        ),
    ]));
    let image_paint = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("IMAGE")),
        ("opacity".to_owned(), KiwiValue::Float(1.0)),
        ("visible".to_owned(), KiwiValue::Bool(true)),
        ("imageScaleMode".to_owned(), KiwiValue::enum_named("FILL")),
        (
            "image".to_owned(),
            KiwiValue::Object(BTreeMap::from([(
                "hash".to_owned(),
                KiwiValue::Bytes(wire_hash_bytes),
            )])),
        ),
    ]));
    // "Hello World!": 0..6 default, 6..11 ("World") styleID 1 with [SOLID, IMAGE], 11..12 ("!") styleID 2 with [IMAGE].
    let char_style_ids: Vec<KiwiValue> = [0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 2]
        .into_iter()
        .map(KiwiValue::Uint)
        .collect();
    let style_override_multi = KiwiValue::Object(BTreeMap::from([
        ("styleID".to_owned(), KiwiValue::Uint(1)),
        ("fontSize".to_owned(), KiwiValue::Float(20.0)),
        (
            "fillPaints".to_owned(),
            KiwiValue::Array(vec![distinct_solid_paint, image_paint.clone()]),
        ),
    ]));
    let style_override_image_only = KiwiValue::Object(BTreeMap::from([
        ("styleID".to_owned(), KiwiValue::Uint(2)),
        ("fontSize".to_owned(), KiwiValue::Float(22.0)),
        ("fillPaints".to_owned(), KiwiValue::Array(vec![image_paint])),
    ]));
    let text_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 2)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("TEXT")),
        (
            "name".to_owned(),
            KiwiValue::String("InlineImageText".to_owned()),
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
                ("x".to_owned(), KiwiValue::Float(200.0)),
                ("y".to_owned(), KiwiValue::Float(40.0)),
            ])),
        ),
        ("fontSize".to_owned(), KiwiValue::Float(16.0)),
        (
            "textData".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                (
                    "characters".to_owned(),
                    KiwiValue::String("Hello World!".to_owned()),
                ),
                (
                    "characterStyleIDs".to_owned(),
                    KiwiValue::Array(char_style_ids),
                ),
                (
                    "styleOverrideTable".to_owned(),
                    KiwiValue::Array(vec![style_override_multi, style_override_image_only]),
                ),
            ])),
        ),
    ]));
    let msg = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID".to_owned(), KiwiValue::Uint(0)),
        ("ackID".to_owned(), KiwiValue::Uint(0)),
        (
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![doc_nc, page_nc, text_nc]),
        ),
    ]));
    let data = encode_message(schema, "Message", &msg).expect("encode text msg");
    let canvas_fig = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("encode container");
    let fig1 = write_zip_archive(&BTreeMap::from([
        (
            "canvas.fig".to_owned(),
            ZipWriteEntry {
                data: canvas_fig,
                deflate: true,
            },
        ),
        (
            format!("images/{wire_hash_hex}"),
            ZipWriteEntry {
                data: png_bytes.clone(),
                deflate: false,
            },
        ),
    ]))
    .expect("write zip");

    let (mut doc, assets) = compiler
        .import_fig(&fig1)
        .expect("import inline image text");
    let text_id = doc
        .nodes
        .values()
        .find(|n| n.name == "InlineImageText")
        .expect("InlineImageText")
        .id
        .clone();

    // Move & resize the Text node so export rebuilds its NodeChange instead of reusing wire_store.
    {
        let tn = doc.nodes.get_mut(&text_id).expect("text node");
        tn.transform.m02 = 42.0;
        tn.width = 260.0;
    }

    let fig2 = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile edited inline image text");
    let zip2 = read_zip_archive(&fig2).expect("read zip2");
    assert_eq!(
        zip2.get(&format!("images/{wire_hash_hex}")),
        Some(&png_bytes)
    );

    let container2 = decode_fig_container(&zip2["canvas.fig"]).expect("decode container2");
    let schema2 = decode_binary_schema(&container2.schema_raw).expect("decode schema2");
    let msg2 = decode_message(&schema2, "Message", &container2.data_raw).expect("decode msg2");
    let compiled_text = msg2
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("ncs")
        .iter()
        .find(|nc| nc.field("name").and_then(KiwiValue::as_str) == Some("InlineImageText"))
        .expect("compiled InlineImageText");
    let override_table = compiled_text
        .field("textData")
        .and_then(|td| td.field("styleOverrideTable"))
        .and_then(KiwiValue::as_array)
        .expect("styleOverrideTable");

    // Verify [SOLID, IMAGE] multi-paint override preserved BOTH paints in original order.
    let multi_entry = override_table
        .iter()
        .find(|e| {
            e.field("fontSize")
                .and_then(KiwiValue::as_f32)
                .is_some_and(|fs| (fs - 20.0).abs() < 1e-3)
        })
        .expect("multi-paint override entry");
    let multi_paints = multi_entry
        .field("fillPaints")
        .and_then(KiwiValue::as_array)
        .expect("multi fillPaints");
    assert_eq!(
        multi_paints.len(),
        2,
        "must preserve both SOLID and IMAGE paints"
    );
    assert_eq!(
        multi_paints[0].field("type").and_then(KiwiValue::as_str),
        Some("SOLID")
    );
    assert!(
        (multi_paints[0]
            .field("opacity")
            .and_then(KiwiValue::as_f32)
            .expect("solid paint opacity")
            - 0.5)
            .abs()
            < 1e-4,
        "preserved SOLID paint in [SOLID, IMAGE] override must keep its captured opacity"
    );
    assert_eq!(
        multi_paints[0]
            .field("visible")
            .and_then(KiwiValue::as_bool),
        Some(true)
    );
    assert_eq!(
        multi_paints[1].field("type").and_then(KiwiValue::as_str),
        Some("IMAGE")
    );
    let multi_img_hash = multi_paints[1]
        .field("image")
        .and_then(|img| img.field("hash"))
        .and_then(KiwiValue::as_bytes)
        .map(hex::encode)
        .expect("multi override IMAGE hash");
    assert_eq!(multi_img_hash, wire_hash_hex);

    // Verify [IMAGE]-only override also preserved its IMAGE paint.
    let img_only_entry = override_table
        .iter()
        .find(|e| {
            e.field("fontSize")
                .and_then(KiwiValue::as_f32)
                .is_some_and(|fs| (fs - 22.0).abs() < 1e-3)
        })
        .expect("image-only override entry");
    let img_only_paints = img_only_entry
        .field("fillPaints")
        .and_then(KiwiValue::as_array)
        .expect("image-only fillPaints");
    assert_eq!(img_only_paints.len(), 1);
    assert_eq!(
        img_only_paints[0].field("type").and_then(KiwiValue::as_str),
        Some("IMAGE")
    );
}

#[test]
fn wrapped_auto_layout_space_between_align_content_roundtrips() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-1");
    let frame_id = NodeId::new("wrap.row");

    let mut doc = AkDesignDocument {
        name: "Wrap AlignContent".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![frame_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        frame_id.clone(),
        NodeRecord {
            id: frame_id.clone(),
            source_id: Some(SourceId::new("wrap.row").expect("sid")),
            parent: Some(page_id),
            kind: NodeKind::Frame,
            name: "WrapRow".to_owned(),
            width: 320.0,
            height: 160.0,
            auto_layout: Some(AutoLayout {
                mode: LayoutMode::Horizontal,
                wrap: true,
                align_content: Some(Align::SpaceBetween),
                ..Default::default()
            }),
            ..Default::default()
        },
    );

    let fig = compiler
        .compile_fig(&doc, &AssetStore::new(), None)
        .expect("compile wrapped frame");
    let (rt, _) = compiler.import_fig(&fig).expect("import wrapped frame");
    let frame_guid = rt.nodes[&frame_id].wire_guid.expect("frame guid");
    let zip = read_zip_archive(&fig).expect("read fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    let wire_frame = msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges")
        .iter()
        .rev()
        .find(|nc| {
            nc.field("guid").is_some_and(|g| {
                g.field("sessionID").and_then(KiwiValue::as_u32) == Some(frame_guid.session_id)
                    && g.field("localID").and_then(KiwiValue::as_u32) == Some(frame_guid.local_id)
            })
        })
        .expect("wire frame");
    assert_eq!(
        wire_frame
            .field("stackCounterAlignContent")
            .and_then(KiwiValue::as_str),
        Some("SPACE_BETWEEN")
    );
    assert_eq!(
        rt.nodes[&frame_id]
            .auto_layout
            .as_ref()
            .expect("auto_layout")
            .align_content,
        Some(Align::SpaceBetween)
    );
}
