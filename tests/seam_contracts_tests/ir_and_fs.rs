use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::DesignError;
use akort_design::ir::hash::sha256_hex;
use akort_design::ir::{
    AkDesignDocument, Align, AutoLayout, CanonicalJsonSerializer, ColorRgba, CompactWireStore,
    DerivedTextData, DerivedTextGlyph, DiffValue, FieldPresenceMask, FigClientMeta, FigMetaJson,
    FigRenderCoordinates, FigThumbnailSize, FixReplacement, FontSpec, LayoutMode, NodeId, NodeKind,
    NodeRecord, NodeSummary, OccurrenceId, PageSummary, Paint, PaintKind, PluginDataRecord,
    PreservedFigData, PropertyValue, RawWireField, SavedLayoutGeometry, SharedStyle,
    SharedStyleKind, SourceId, TextData, TextStyle, Transform2D, UnknownEffectRaw, UnknownPaintRaw,
    VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, WireBlobSlice,
    WireByteRange, WireGuid, WireNodeSlice, sha256_canonical_json, to_property_value,
};

#[test]
fn ir_determinism_and_negative_zero() {
    let valid_id = SourceId::new("topbar.new-thread-btn").expect("valid semantic source id");
    let other_id = SourceId::new("sidebar.item").expect("valid semantic source id");
    for bad in ["Frame 1", "Bad_Id", "", "a..b"] {
        assert!(
            SourceId::new(bad).is_err(),
            "expected invalid SourceId to be rejected: {bad:?}"
        );
    }

    let occ_root = OccurrenceId::from_source(&valid_id);
    let occ_child = occ_root.child("label");
    let occ_direct = OccurrenceId::new(occ_child.as_str());
    assert_ne!(occ_root.as_str(), occ_child.as_str());
    assert_eq!(occ_child.as_str(), occ_direct.as_str());

    let guid_a = WireGuid {
        session_id: 1,
        local_id: 10,
    };
    let guid_b = WireGuid {
        session_id: 1,
        local_id: 20,
    };
    assert_ne!(guid_a, guid_b);

    let node_a = NodeRecord {
        id: NodeId::from(valid_id.clone()),
        source_id: Some(valid_id),
        wire_guid: Some(guid_a),
        kind: NodeKind::Frame,
        name: "New Thread".into(),
        opacity: -0.0,
        width: -0.0,
        height: 40.0,
        transform: Transform2D {
            m00: 1.0,
            m01: -0.0,
            m02: -0.0,
            m10: -0.0,
            m11: 1.0,
            m12: -0.0,
        },
        ..Default::default()
    };
    let node_b = NodeRecord {
        id: NodeId::from(other_id.clone()),
        source_id: Some(other_id),
        wire_guid: Some(guid_b),
        kind: NodeKind::Text,
        name: "Item".into(),
        opacity: 1.0,
        width: 120.0,
        height: -0.0,
        transform: Transform2D::default(),
        ..Default::default()
    };

    let col_alpha = VariableCollection {
        name: "Alpha".into(),
        default_mode: "dark".into(),
        modes: Vec::new(),
        variables: BTreeMap::new(),
    };
    let col_zeta = VariableCollection {
        name: "Zeta".into(),
        default_mode: "light".into(),
        modes: Vec::new(),
        variables: BTreeMap::new(),
    };

    let mut preserved = PreservedFigData::default();
    preserved.node_field_presence.insert(
        guid_a,
        FieldPresenceMask {
            present_fields: BTreeSet::from(["opacity".into(), "size".into()]),
            omitted_fields: BTreeSet::from(["effects".into()]),
        },
    );
    preserved.derived_text.insert(
        guid_b,
        DerivedTextData {
            glyphs: vec![DerivedTextGlyph {
                commands_blob: 1,
                position_x: Some(12.5),
                position_y: Some(0.0),
                rotation: 0.0,
                font_size: 14.0,
                first_character: Some(0),
                style_id: None,
                emoji_code_points: Vec::new(),
            }],
            glyph_blobs: vec![1, 2, 3],
            raw_kiwi_bytes: vec![0x01, 0x02, 0x03, 0x00],
            truncation_start_index: None,
            is_blank_layout: false,
            ..DerivedTextData::default()
        },
    );
    preserved.plugin_data.insert(
        guid_a,
        vec![
            PluginDataRecord {
                plugin_id: "com.foreign.plugin".into(),
                key: "opaque".into(),
                value: "preserve-verbatim".into(),
            },
            PluginDataRecord {
                plugin_id: "akort.design".into(),
                key: "semantic_id".into(),
                value: "topbar.new-thread-btn".into(),
            },
        ],
    );

    let mut doc1 = AkDesignDocument::default();
    doc1.nodes.insert(node_a.id.clone(), node_a.clone());
    doc1.nodes.insert(node_b.id.clone(), node_b.clone());
    doc1.collections.insert("alpha".into(), col_alpha.clone());
    doc1.collections.insert("zeta".into(), col_zeta.clone());
    doc1.preserved = Some(preserved.clone().into());

    let mut doc2 = AkDesignDocument::default();
    doc2.nodes.insert(node_b.id.clone(), node_b);
    doc2.nodes.insert(node_a.id.clone(), node_a);
    doc2.collections.insert("zeta".into(), col_zeta);
    doc2.collections.insert("alpha".into(), col_alpha);
    doc2.preserved = Some(preserved.into());

    doc1.normalize();
    doc2.normalize();

    let json1 = serde_json::to_string(&doc1).expect("serialize doc1");
    let json2 = serde_json::to_string(&doc2).expect("serialize doc2");
    assert_eq!(json1, json2);
    assert!(
        !json1.contains("-0.0"),
        "normalized JSON contained -0.0: {json1}"
    );

    let round_tripped: AkDesignDocument = serde_json::from_str(&json1).expect("deserialize doc1");
    let rt_preserved = round_tripped
        .preserved
        .expect("preserved fig data retained");
    let plugins = rt_preserved
        .plugin_data
        .get(&guid_a)
        .expect("plugin data retained");
    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins[0].plugin_id, "com.foreign.plugin");
    assert_eq!(plugins[0].value, "preserve-verbatim");
    let mask = rt_preserved
        .node_field_presence
        .get(&guid_a)
        .expect("field presence mask retained");
    assert!(mask.present_fields.contains("opacity"));
    assert!(mask.omitted_fields.contains("effects"));
    let derived = rt_preserved
        .derived_text
        .get(&guid_b)
        .expect("derived text retained");
    assert_eq!(derived.glyph_blobs, vec![1, 2, 3]);
    assert_eq!(derived.raw_kiwi_bytes, vec![0x01, 0x02, 0x03, 0x00]);
    assert_eq!(derived.glyphs.len(), 1);
    assert_eq!(derived.glyphs[0].position_x, Some(12.5));
}

#[test]
fn preserved_fig_data_survives_normalize_verbatim() {
    let guid = WireGuid::new(2, 42);
    let raw_neg_zero_bytes = (-0.0_f32).to_le_bytes().to_vec();
    let mut unmodeled = BTreeMap::new();
    unmodeled.insert(
        "rawOffset".into(),
        RawWireField {
            kiwi_bytes: raw_neg_zero_bytes.clone(),
        },
    );

    let mut preserved = PreservedFigData::default();
    preserved.saved_geometry.insert(
        guid,
        SavedLayoutGeometry {
            size_x: -0.0,
            size_y: -0.0,
            transform: Transform2D {
                m00: 1.0,
                m01: -0.0,
                m02: -0.0,
                m10: -0.0,
                m11: 1.0,
                m12: -0.0,
            },
        },
    );
    preserved.node_unmodeled_fields.insert(guid, unmodeled);
    preserved.derived_text.insert(
        guid,
        DerivedTextData {
            glyphs: vec![DerivedTextGlyph {
                commands_blob: 7,
                position_x: Some(-0.0),
                position_y: Some(-0.0),
                rotation: -0.0,
                font_size: -0.0,
                first_character: Some(0),
                style_id: None,
                emoji_code_points: Vec::new(),
            }],
            glyph_blobs: vec![7],
            raw_kiwi_bytes: raw_neg_zero_bytes.clone(),
            truncation_start_index: None,
            is_blank_layout: false,
            ..DerivedTextData::default()
        },
    );

    let artboard_id = NodeId::new("screen.home");
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(
        artboard_id.clone(),
        NodeRecord {
            id: artboard_id.clone(),
            kind: NodeKind::Frame,
            is_artboard: true,
            opacity: -0.0,
            width: -0.0,
            ..Default::default()
        },
    );
    doc.preserved = Some(preserved.into());

    doc.normalize();

    let node = doc.nodes.get(&artboard_id).expect("artboard node present");
    assert!(node.is_artboard);
    assert_eq!(node.opacity.to_bits(), 0.0_f32.to_bits());
    assert_eq!(node.width.to_bits(), 0.0_f32.to_bits());

    let kept = doc.preserved.as_ref().expect("preserved fig data kept");
    let geom = kept.saved_geometry.get(&guid).expect("saved_geometry kept");
    assert_eq!(geom.size_x.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.size_y.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m01.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m02.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m10.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m12.to_bits(), (-0.0_f32).to_bits());

    let unmodeled_field = kept
        .node_unmodeled_fields
        .get(&guid)
        .and_then(|fields| fields.get("rawOffset"))
        .expect("node_unmodeled_fields rawOffset retained");
    assert_eq!(unmodeled_field.kiwi_bytes, raw_neg_zero_bytes);

    let derived = kept.derived_text.get(&guid).expect("derived_text retained");
    assert_eq!(derived.glyph_blobs, vec![7]);
    assert_eq!(derived.raw_kiwi_bytes, raw_neg_zero_bytes);
    let glyph = derived.glyphs.first().expect("derived glyph retained");
    assert_eq!(
        glyph.position_x.expect("position_x").to_bits(),
        (-0.0_f32).to_bits()
    );
    assert_eq!(
        glyph.position_y.expect("position_y").to_bits(),
        (-0.0_f32).to_bits()
    );
    assert_eq!(glyph.rotation.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(glyph.font_size.to_bits(), (-0.0_f32).to_bits());
}

#[cfg(unix)]
#[test]
fn jailed_fs_security_and_atomic_write() {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use akort_design::fs::{JailedFs, WorkspaceFs};

    let jail_dir = tempfile::tempdir().expect("create jail tempdir");
    let outside_dir = tempfile::tempdir().expect("create outside tempdir");
    let outside_secret = outside_dir.path().join("secret.txt");
    std::fs::write(&outside_secret, b"top-secret").expect("write outside secret");

    let fs = JailedFs::new(jail_dir.path()).expect("init JailedFs");
    assert!(!fs.root_display().is_empty());

    let content = "design \"Smoke\" version=1 {}\n";
    fs.write_atomic("nested/hello.akdesign", content.as_bytes())
        .expect("atomic write inside jail");
    assert!(
        fs.exists("nested/hello.akdesign")
            .expect("exists inside jail")
    );
    assert_eq!(
        fs.read_to_string("nested/hello.akdesign", 1024)
            .expect("read back string"),
        content
    );

    let digest = fs
        .stat_digest("nested/hello.akdesign")
        .expect("stat digest inside jail");
    assert_eq!(digest.len, content.len() as u64);
    assert_eq!(digest.sha256.len(), 64);
    assert!(digest.sha256.bytes().all(|b| b.is_ascii_hexdigit()));

    let entries = fs.list_dir("nested").expect("list nested dir");
    assert!(
        entries
            .iter()
            .any(|e| !e.is_dir && e.rel_path.ends_with("hello.akdesign"))
    );

    for bad_path in [
        "../escape.txt",
        "a/../../escape.txt",
        "/etc/passwd",
        "bad\0name.txt",
    ] {
        assert!(
            matches!(
                fs.read_bytes(bad_path, 1024),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected PathOutsideRoot for {bad_path:?}"
        );
    }

    let file_link = jail_dir.path().join("link.txt");
    symlink(&outside_secret, &file_link).expect("create file symlink");
    let dir_link = jail_dir.path().join("link_dir");
    symlink(outside_dir.path(), &dir_link).expect("create dir symlink");

    for escaped in ["link.txt", "link_dir/secret.txt"] {
        assert!(
            matches!(
                fs.read_bytes(escaped, 1024),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected symlink read_bytes to fail closed for {escaped}"
        );
        assert!(
            matches!(
                fs.read_to_string(escaped, 1024),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected symlink read_to_string to fail closed for {escaped}"
        );
        assert!(
            matches!(
                fs.stat_digest(escaped),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected symlink stat_digest to fail closed for {escaped}"
        );
    }

    let fifo_path = jail_dir.path().join("trap.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
    assert!(matches!(
        fs.read_bytes("trap.fifo", 1024),
        Err(DesignError::PathOutsideRoot { .. })
    ));

    assert!(matches!(
        fs.read_bytes("nested/hello.akdesign", 2),
        Err(DesignError::LimitExceeded { .. })
    ));
}

#[cfg(not(unix))]
#[test]
fn jailed_fs_unsupported_on_non_unix() {
    use akort_design::fs::JailedFs;

    let err = JailedFs::new(".").expect_err("non-unix JailedFs must fail closed");
    assert!(matches!(err, DesignError::UnsupportedPlatformJail));
    assert_eq!(
        err.code(),
        akort_design::error::ErrorCode::UnsupportedPlatformJail
    );
}

#[test]
fn sha256_canonical_json_golden_matches_serde_json_to_value() {
    fn baseline_sha256<T: serde::Serialize>(val: &T) -> String {
        let json_val = serde_json::to_value(val).expect("serde_json::to_value");
        let bytes = serde_json::to_vec(&json_val).expect("serde_json::to_vec");
        sha256_hex(&bytes)
    }

    let paint = Paint {
        visible: true,
        opacity: 0.96,
        blend_mode: akort_design::ir::BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.1, 0.25, 0.75, 1.0),
            token_ref: Some("$colors.brand".into()),
        },
    };
    let auto_layout = AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 12.345,
        wrap: true,
        align_content: Some(Align::SpaceBetween),
        counter_axis_spacing: Some(4.5),
        ..Default::default()
    };
    let text_data = TextData {
        content: "Hello Sunrise".into(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".into(),
                style: "SemiBold".into(),
                weight: 600,
                italic: false,
            },
            font_size: 14.25,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut var_def = VariableDef {
        name: "surface.primary".into(),
        var_type: VariableType::Color,
        values_by_mode: BTreeMap::from([
            (
                "dark".into(),
                VariableValue::Color(ColorRgba::new(0.1, 0.1, 0.12, 1.0)),
            ),
            ("light".into(), VariableValue::Float(12.345)),
        ]),
        description: Some("Primary surface".into()),
        semantic: None,
        usage: None,
    };
    var_def.normalize();
    let collection = VariableCollection {
        name: "Tokens".into(),
        default_mode: "light".into(),
        modes: vec![VariableMode {
            id: "m1".into(),
            name: "light".into(),
        }],
        variables: BTreeMap::from([("surface.primary".into(), var_def.clone())]),
    };
    let style = SharedStyle {
        name: "CardFill".into(),
        kind: SharedStyleKind::Paint,
        paints: vec![paint.clone()],
        text_style: Some(text_data.default_style.clone()),
        effects: Vec::new(),
        documentation: None,
        guides: Vec::new(),
    };
    let mut node = NodeRecord {
        id: NodeId::new("screen.card"),
        source_id: Some(SourceId::new("screen.card").expect("valid")),
        wire_guid: Some(WireGuid::new(3, 99)),
        kind: NodeKind::Frame,
        name: "Card".into(),
        opacity: 0.96,
        width: 320.1,
        height: 180.25,
        fills: vec![paint.clone()],
        auto_layout: Some(auto_layout.clone()),
        text: Some(text_data.clone()),
        ..Default::default()
    };
    node.normalize();

    assert_eq!(sha256_canonical_json(&paint), baseline_sha256(&paint));
    assert_eq!(
        sha256_canonical_json(&auto_layout),
        baseline_sha256(&auto_layout)
    );
    assert_eq!(
        sha256_canonical_json(&text_data),
        baseline_sha256(&text_data)
    );
    assert_eq!(sha256_canonical_json(&var_def), baseline_sha256(&var_def));
    assert_eq!(
        sha256_canonical_json(&collection),
        baseline_sha256(&collection)
    );
    assert_eq!(sha256_canonical_json(&style), baseline_sha256(&style));
    assert_eq!(sha256_canonical_json(&node), baseline_sha256(&node));
}

#[test]
fn property_value_wire_types_and_project_limits_contracts() {
    // PropertyValue: exact i64/u64 fidelity & -0.0 -> 0.0 normalization
    let neg_big: i64 = -9_007_199_254_740_993;
    let pos_big: u64 = u64::MAX;
    let mut prop: PropertyValue = serde_json::from_str(&format!(
        r#"{{"neg":{neg_big},"pos":{pos_big},"z":-0.0,"arr":[-0.0,true,null,"ok"]}}"#
    ))
    .expect("deserialize PropertyValue");
    assert_eq!(
        prop.get("neg").and_then(PropertyValue::as_i64),
        Some(neg_big)
    );
    assert_eq!(
        prop.get("pos").and_then(PropertyValue::as_u64),
        Some(pos_big)
    );
    prop.normalize();
    let prop_json = serde_json::to_string(&prop).expect("serialize PropertyValue");
    assert!(!prop_json.contains("-0.0"));
    assert!(serde_json::to_string(&PropertyValue::Float(f64::NAN)).is_err());
    let from_struct = to_property_value(&WireByteRange::new(4, 12)).expect("to_property_value");
    assert_eq!(
        serde_json::to_string(&from_struct).expect("sorted keys"),
        r#"{"len":12,"offset":4}"#
    );

    // bytes_b64: accepts both standard base64 string AND legacy [u8] JSON array
    let legacy_raw: RawWireField =
        serde_json::from_str(r#"{"kiwi_bytes":[1,2,3,255]}"#).expect("legacy [u8]");
    assert_eq!(legacy_raw.kiwi_bytes, vec![1, 2, 3, 255]);
    let b64_json = serde_json::to_string(&legacy_raw).expect("serialize b64");
    assert!(b64_json.contains("\"AQID/w==\""));
    let rt_raw: RawWireField = serde_json::from_str(&b64_json).expect("decode b64");
    assert_eq!(rt_raw, legacy_raw);

    // CompactWireStore + DerivedTextData + FigMetaJson + UnknownPaintRaw/EffectRaw
    let guid = WireGuid::new(1, 7);
    let store = CompactWireStore {
        message_deflated: vec![10, 20, 30],
        message_uncompressed_len: 128,
        data_sha256: sha256_hex(b"sample"),
        node_slices: BTreeMap::from([(
            guid,
            vec![WireNodeSlice {
                range: WireByteRange::new(0, 64),
                record_order: 0,
                is_removed: false,
            }],
        )]),
        blob_slices: vec![WireBlobSlice {
            entry_range: WireByteRange::new(64, 32),
            payload_range: WireByteRange::new(66, 29),
        }],
        header_field_ranges: vec![WireByteRange::new(0, 4)],
        render_only: None,
    };
    let store_rt: CompactWireStore =
        serde_json::from_str(&serde_json::to_string(&store).expect("ser store")).expect("de store");
    assert_eq!(store_rt, store);
    assert!(store_rt.has_node(guid));
    assert!(store_rt.has_blob(0));
    assert!(store_rt.estimated_heap_bytes() > 0);

    let derived = DerivedTextData {
        glyphs: vec![DerivedTextGlyph {
            commands_blob: 2,
            position_x: Some(1.5),
            position_y: Some(2.5),
            rotation: 0.0,
            font_size: 16.0,
            first_character: Some(0),
            style_id: None,
            emoji_code_points: Vec::new(),
        }],
        glyph_blobs: vec![2],
        raw_kiwi_bytes: vec![9, 8, 7],
        truncation_start_index: None,
        is_blank_layout: false,
        ..DerivedTextData::default()
    };
    let derived_rt: DerivedTextData =
        serde_json::from_str(&serde_json::to_string(&derived).expect("ser derived"))
            .expect("de derived");
    assert_eq!(derived_rt, derived);

    let meta = FigMetaJson {
        client_meta: Some(FigClientMeta {
            background_color: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            thumbnail_size: Some(FigThumbnailSize {
                width: 1.0,
                height: 1.0,
            }),
            render_coordinates: Some(FigRenderCoordinates {
                x: -10.5,
                y: 0.0,
                width: 100.0,
                height: 200.0,
            }),
        }),
        file_name: Some("Sunrise".into()),
        developer_related_links: Vec::new(),
        exported_at: Some("1980-01-01T00:00:00.000Z".into()),
    };
    let meta_rt: FigMetaJson =
        serde_json::from_str(&serde_json::to_string(&meta).expect("ser meta")).expect("de meta");
    assert_eq!(meta_rt, meta);

    let mut paint_raw = UnknownPaintRaw::from_metadata(PropertyValue::Float(-0.0));
    paint_raw.normalize();
    let mut effect_raw = UnknownEffectRaw::from_kiwi_bytes(vec![4, 5]);
    effect_raw.normalize();
    assert!(!paint_raw.is_empty() && !effect_raw.is_empty());

    // FixReplacement & DiffValue
    let mut fix_f = FixReplacement::Float(-0.0);
    fix_f.normalize();
    assert_eq!(
        serde_json::to_string(&FixReplacement::Float(1.0)).expect("1.0"),
        "1.0"
    );
    assert!(serde_json::to_string(&FixReplacement::Float(f32::NAN)).is_err());

    let summary = DiffValue::from(NodeSummary::from_node(&NodeRecord::default()));
    let page_sum = DiffValue::from(PageSummary {
        id: "p1".into(),
        name: "Page 1".into(),
        background: None,
        background_token: None,
        root_children: vec!["n1".into()],
    });
    assert!(!summary.to_compact_string().is_empty());
    assert!(!page_sum.to_compact_string().is_empty());
}

#[test]
fn fix_replacement_widened_f64_and_bounds() {
    let serialized = serde_json::to_string(&FixReplacement::Float(0.1_f32)).expect("ser 0.1_f32");
    assert_eq!(serialized, "0.10000000149011612");
    assert_eq!(
        serialized,
        serde_json::to_string(&serde_json::json!(0.1_f32)).expect("json!(0.1_f32)")
    );

    let rt: FixReplacement = serde_json::from_str("0.10000000149011612").expect("de widened float");
    assert_eq!(rt, FixReplacement::Float(0.1_f32));

    assert!(serde_json::from_str::<FixReplacement>("1e40").is_err());
    assert!(serde_json::from_str::<FixReplacement>("-1e40").is_err());

    let neg_zero: FixReplacement = serde_json::from_str("-0.0").expect("de -0.0");
    match neg_zero {
        FixReplacement::Float(v) => assert_eq!(v.to_bits(), 0.0_f32.to_bits()),
        other => panic!("expected Float(0.0), got {other:?}"),
    }
    assert_eq!(
        serde_json::to_string(&FixReplacement::Float(-0.0)).expect("ser -0.0"),
        "0.0"
    );

    assert_eq!(
        serde_json::from_str::<FixReplacement>("42").expect("de 42"),
        FixReplacement::Float(42.0)
    );
    assert_eq!(
        serde_json::from_str::<FixReplacement>("-5").expect("de -5"),
        FixReplacement::Float(-5.0)
    );

    // F9: Both signed f32 extrema must round-trip losslessly (even when JSON parses 1 f64 ULP above f32::MAX)
    for extreme in [f32::MAX, f32::MIN] {
        let s = serde_json::to_string(&FixReplacement::Float(extreme)).expect("ser extreme");
        let rt: FixReplacement = serde_json::from_str(&s).expect("de extreme");
        assert_eq!(rt, FixReplacement::Float(extreme));
    }
    assert!(serde_json::from_str::<FixReplacement>("3.5e38").is_err());
    assert!(serde_json::from_str::<FixReplacement>("-3.5e38").is_err());
}

#[test]
fn unknown_paint_and_effect_preserve_explicit_metadata_null() {
    let paint_absent: UnknownPaintRaw = serde_json::from_str("{}").expect("paint absent");
    assert_eq!(paint_absent.metadata, None);
    assert_eq!(serde_json::to_string(&paint_absent).expect("ser"), "{}");

    let paint_null: UnknownPaintRaw =
        serde_json::from_str(r#"{"metadata":null}"#).expect("paint null");
    assert_eq!(paint_null.metadata, Some(PropertyValue::Null));
    assert_eq!(
        serde_json::to_string(&paint_null).expect("ser"),
        r#"{"metadata":null}"#
    );

    let effect_absent: UnknownEffectRaw = serde_json::from_str("{}").expect("effect absent");
    assert_eq!(effect_absent.metadata, None);
    assert_eq!(serde_json::to_string(&effect_absent).expect("ser"), "{}");

    let effect_null: UnknownEffectRaw =
        serde_json::from_str(r#"{"metadata":null}"#).expect("effect null");
    assert_eq!(effect_null.metadata, Some(PropertyValue::Null));
    assert_eq!(
        serde_json::to_string(&effect_null).expect("ser"),
        r#"{"metadata":null}"#
    );
}

#[test]
fn diff_value_summaries_reject_extra_fields_without_loss() {
    let node_exact = NodeSummary::from_node(&NodeRecord::default());
    let node_exact_json = serde_json::to_string(&node_exact).expect("ser node summary");
    let node_exact_dv: DiffValue =
        serde_json::from_str(&node_exact_json).expect("de exact node summary");
    assert!(matches!(node_exact_dv, DiffValue::NodeSummary(_)));

    let page_exact = PageSummary {
        id: "p1".into(),
        name: "Page 1".into(),
        background: None,
        background_token: None,
        root_children: vec!["n1".into()],
    };
    let page_exact_json = serde_json::to_string(&page_exact).expect("ser page summary");
    let page_exact_dv: DiffValue =
        serde_json::from_str(&page_exact_json).expect("de exact page summary");
    assert!(matches!(page_exact_dv, DiffValue::PageSummary(_)));

    let node_extra_json = serde_json::json!({
        "id": "n1",
        "source_id": null,
        "kind": "Frame",
        "is_artboard": true,
        "name": "Hero",
        "parent": null,
        "width": 100.0,
        "height": 50.0,
        "fills": [],
        "text": "hi",
        "children": ["c1"]
    })
    .to_string();
    let node_extra_dv: DiffValue =
        serde_json::from_str(&node_extra_json).expect("de node with extras");
    assert!(matches!(node_extra_dv, DiffValue::Property(_)));
    let node_rt: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&node_extra_dv).expect("ser node extra"))
            .expect("parse node extra rt");
    for key in [
        "id",
        "source_id",
        "kind",
        "is_artboard",
        "name",
        "parent",
        "width",
        "height",
        "fills",
        "text",
        "children",
    ] {
        assert!(node_rt.get(key).is_some(), "missing key {key}: {node_rt}");
    }

    let page_extra_json = serde_json::json!({
        "id": "p1",
        "name": "Page 1",
        "background": null,
        "root_children": ["n1"],
        "extra_meta": "keep-me"
    })
    .to_string();
    let page_extra_dv: DiffValue =
        serde_json::from_str(&page_extra_json).expect("de page with extra");
    assert!(matches!(page_extra_dv, DiffValue::Property(_)));
    let page_rt: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&page_extra_dv).expect("ser page extra"))
            .expect("parse page extra rt");
    assert_eq!(
        page_rt
            .get("extra_meta")
            .and_then(serde_json::Value::as_str),
        Some("keep-me")
    );

    // F11: PageSummary.background with unknown nested fields must NOT drop fields
    let page_bg_extra_json = serde_json::json!({
        "id": "p1",
        "name": "Page 1",
        "background": {"r": 1.0, "g": 0.5, "b": 0.25, "a": 1.0, "space": "display-p3"},
        "root_children": ["n1"]
    })
    .to_string();
    let page_bg_extra_dv: DiffValue =
        serde_json::from_str(&page_bg_extra_json).expect("de page with nested bg extra");
    assert!(matches!(page_bg_extra_dv, DiffValue::Property(_)));
    let page_bg_rt: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&page_bg_extra_dv).expect("ser page bg extra"))
            .expect("parse page bg extra rt");
    assert_eq!(
        page_bg_rt["background"]["space"].as_str(),
        Some("display-p3")
    );

    let page_bg_exact = PageSummary {
        id: "p2".into(),
        name: "Page 2".into(),
        background: Some(ColorRgba::new(0.25, 0.5, 0.75, 1.0).into()),
        background_token: None,
        root_children: vec![],
    };
    let page_bg_exact_dv: DiffValue =
        serde_json::from_str(&serde_json::to_string(&page_bg_exact).expect("ser page bg exact"))
            .expect("de page bg exact");
    assert!(matches!(page_bg_exact_dv, DiffValue::PageSummary(_)));

    // F24: Positional array for background must NOT coerce into ColorRgba
    let page_bg_array_json = serde_json::json!({
        "id": "p3",
        "name": "Page 3",
        "background": [1.0, 0.5, 0.25, 1.0],
        "root_children": []
    })
    .to_string();
    let page_bg_array_dv: DiffValue =
        serde_json::from_str(&page_bg_array_json).expect("de page with array bg");
    assert!(matches!(page_bg_array_dv, DiffValue::Property(_)));
    let page_bg_array_rt: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&page_bg_array_dv).expect("ser array bg"))
            .expect("parse array bg rt");
    assert!(page_bg_array_rt["background"].is_array());
}

#[test]
fn map_key_serializer_bool_and_float_parity() {
    use serde::ser::SerializeMap;

    struct MixedFloatKeys;
    impl serde::Serialize for MixedFloatKeys {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(4))?;
            map.serialize_entry(&0.1_f32, "tenth")?;
            map.serialize_entry(&0.0_f32, "zero")?;
            map.serialize_entry(&-2.25_f64, "neg")?;
            map.serialize_entry(&1.5_f64, "one_half")?;
            map.end()
        }
    }

    struct NonFiniteF32Key(f32);
    impl serde::Serialize for NonFiniteF32Key {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry(&self.0, "bad")?;
            map.end()
        }
    }

    struct NonFiniteF64Key(f64);
    impl serde::Serialize for NonFiniteF64Key {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry(&self.0, "bad")?;
            map.end()
        }
    }

    let bool_map = BTreeMap::from([(true, "on"), (false, "off")]);
    let bool_expected = r#"{"false":"off","true":"on"}"#;
    let bool_val_bytes =
        serde_json::to_vec(&serde_json::to_value(&bool_map).expect("to_value bool"))
            .expect("to_vec bool");
    assert_eq!(
        CanonicalJsonSerializer::to_canonical_json_string(&bool_map).expect("canonical bool"),
        bool_expected
    );
    assert_eq!(
        sha256_canonical_json(&bool_map),
        sha256_hex(bool_expected.as_bytes())
    );
    assert_eq!(
        sha256_canonical_json(&bool_map),
        sha256_hex(&bool_val_bytes)
    );

    let float_expected = r#"{"-2.25":"neg","0.0":"zero","0.1":"tenth","1.5":"one_half"}"#;
    let float_val_bytes =
        serde_json::to_vec(&serde_json::to_value(&MixedFloatKeys).expect("to_value float"))
            .expect("to_vec float");
    assert_eq!(
        CanonicalJsonSerializer::to_canonical_json_string(&MixedFloatKeys)
            .expect("canonical float"),
        float_expected
    );
    assert_eq!(
        sha256_canonical_json(&MixedFloatKeys),
        sha256_hex(float_expected.as_bytes())
    );
    assert_eq!(
        sha256_canonical_json(&MixedFloatKeys),
        sha256_hex(&float_val_bytes)
    );

    assert!(to_property_value(&NonFiniteF32Key(f32::NAN)).is_err());
    assert!(to_property_value(&NonFiniteF32Key(f32::INFINITY)).is_err());
    assert!(to_property_value(&NonFiniteF64Key(f64::NAN)).is_err());
    assert!(to_property_value(&NonFiniteF64Key(f64::NEG_INFINITY)).is_err());
}
