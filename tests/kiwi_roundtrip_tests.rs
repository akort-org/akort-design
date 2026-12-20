#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use akort_design::error::DesignError;
use akort_design::fixtures::{KIWI_SCHEMA_BIN, openpencil_golden_fig_bytes};
use akort_design::ir::{
    AkDesignDocument, Align, AssetSnapshot, AssetStore, AutoLayout, BlendMode, BooleanOp,
    ColorRgba, CompiledGeometry, ComponentPropDef, ComponentPropType, ConstraintAxis, Constraints,
    CornerRadii, DocumentColorProfile, Effect, EffectKind, EllipseArc, FontFaceData, FontSpec,
    GradientStop, ImageFilters, ImageScaleMode, InstanceOverride, Justify, LayoutBox, LayoutMode,
    LetterSpacing, LineHeight, ListStyle, MaskKind, NodeId, NodeKind, NodeRecord, OccurrenceId,
    OverrideValue, Padding, PageMeta, Paint, PaintKind, PluginDataRecord, PositionedGlyph,
    PreparedRenderData, PreservedFigData, ShapedGlyphRun, ShapedText, SharedStyle, SharedStyleKind,
    SizingMode, SourceId, Stroke, StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights, TextAlign,
    TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration, TextMetrics, TextRun,
    TextStyle, Transform2D, VariableBindings, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue, VectorData, WireGuid,
};
use akort_design::kiwi::{
    ByteReader, ByteWriter, FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiFigCompiler, KiwiValue,
    ZipWriteEntry, compress_raw_deflate, decode_binary_schema, decode_fig_container,
    decode_message, default_fig_schema, encode_binary_schema, encode_fig_container,
    read_zip_archive, utf8_offset_to_utf16, utf16_offset_to_utf8, validate_zstd_frame_header,
    write_zip_archive,
};
use akort_design::limits::{
    MAX_FIG_INPUT_BYTES, MAX_KIWI_DECOMPRESSED_BYTES, MAX_ZIP_ENTRIES, MAX_ZIP_UNCOMPRESSED_BYTES,
    MAX_ZSTD_WINDOW_BYTES,
};
use akort_design::traits::FigCompiler;

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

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
    assert!(preserved.node_field_presence.contains_key(&title_guid));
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

fn build_comprehensive_document() -> (AkDesignDocument, AssetStore) {
    let mut doc = AkDesignDocument {
        name: "Comprehensive Suite".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::DisplayP3,
        ..Default::default()
    };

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
            }],
        },
    );

    let page_id = NodeId::new("page-main");
    let section_id = NodeId::new("section.main");
    let board_id = NodeId::new("board.root");
    let stretch_child_id = NodeId::new("board.stretch-child");
    let group_id = NodeId::new("board.group");
    let rect_id = NodeId::new("board.rect");
    let rrect_id = NodeId::new("board.rrect");
    let ellipse_id = NodeId::new("board.ellipse");
    let line_id = NodeId::new("board.line");
    let poly_id = NodeId::new("board.polygon");
    let star_id = NodeId::new("board.star");
    let vector_id = NodeId::new("board.vector");
    let bool_id = NodeId::new("board.boolean");
    let text_id = NodeId::new("board.rich-text");
    let comp_set_id = NodeId::new("comp.button-set");
    let comp_id = NodeId::new("comp.button");
    let comp_label_id = NodeId::new("comp.button-label");
    let inst_id = NodeId::new("board.button-inst");
    let icon_id = NodeId::new("board.icon");
    let image_id = NodeId::new("board.image");

    let mut assets = AssetStore::new();
    let img_hash = "0123456789abcdef0123456789abcdef01234567";
    let img_bytes = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
    assets.insert(
        img_hash,
        img_bytes.clone(),
        AssetSnapshot {
            sha256: sha256_hex(&img_bytes),
            ext: "png".to_owned(),
            width: Some(1),
            height: Some(1),
            byte_len: img_bytes.len(),
        },
    );

    let mut board_children = vec![
        stretch_child_id.clone(),
        group_id.clone(),
        rect_id.clone(),
        rrect_id.clone(),
        ellipse_id.clone(),
        line_id.clone(),
        poly_id.clone(),
        star_id.clone(),
        vector_id.clone(),
        bool_id.clone(),
        text_id.clone(),
        comp_set_id.clone(),
        inst_id.clone(),
        icon_id.clone(),
        image_id.clone(),
    ];

    // Add 19 blend-mode sample rectangles
    let all_blend_modes = [
        BlendMode::PassThrough,
        BlendMode::Normal,
        BlendMode::Darken,
        BlendMode::Multiply,
        BlendMode::LinearBurn,
        BlendMode::ColorBurn,
        BlendMode::Lighten,
        BlendMode::Screen,
        BlendMode::LinearDodge,
        BlendMode::ColorDodge,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ];
    for (idx, bm) in all_blend_modes.iter().enumerate() {
        let sid = SourceId::new(format!("blend.m{idx}")).expect("blend source id");
        let nid = NodeId::from(sid.clone());
        board_children.push(nid.clone());
        doc.nodes.insert(
            nid.clone(),
            NodeRecord {
                id: nid,
                source_id: Some(sid),
                parent: Some(board_id.clone()),
                kind: NodeKind::Rectangle,
                name: format!("Blend {idx}"),
                blend_mode: *bm,
                width: 10.0,
                height: 10.0,
                ..Default::default()
            },
        );
    }

    doc.pages.push(PageMeta {
        id: page_id.clone(),
        name: "Main Page".to_owned(),
        background: Some(ColorRgba::new(0.08, 0.09, 0.11, 1.0)),
        root_children: vec![section_id.clone()],
    });

    doc.nodes.insert(
        section_id.clone(),
        NodeRecord {
            id: section_id.clone(),
            source_id: Some(SourceId::new("section.main").expect("sid")),
            parent: Some(page_id.clone()),
            children: vec![board_id.clone()],
            kind: NodeKind::Section,
            name: "Main Section".to_owned(),
            width: 1600.0,
            height: 1000.0,
            ..Default::default()
        },
    );

    doc.nodes.insert(
        board_id.clone(),
        NodeRecord {
            id: board_id.clone(),
            source_id: Some(SourceId::new("board.root").expect("sid")),
            parent: Some(section_id.clone()),
            children: board_children,
            kind: NodeKind::Frame,
            is_artboard: true,
            name: "Dashboard".to_owned(),
            clips_content: true,
            width: 800.0,
            height: 600.0,
            auto_layout: Some(AutoLayout {
                mode: LayoutMode::Vertical,
                wrap: true,
                justify: Justify::SpaceBetween,
                align_items: Align::Stretch,
                align_content: Some(Align::Stretch),
                gap: 16.0,
                counter_axis_spacing: None,
                padding: Padding {
                    top: 12.0,
                    right: 16.0,
                    bottom: 20.0,
                    left: 24.0,
                },
                reverse_z_index: true,
                strokes_included_in_layout: true,
                grid_columns: Vec::new(),
                grid_rows: Vec::new(),
            }),
            layout_sizing_h: SizingMode::Hug,
            layout_sizing_v: SizingMode::Fixed,
            min_width: Some(320.0),
            max_width: Some(1440.0),
            pinned_modes: BTreeMap::from([("Theme".to_owned(), "light".to_owned())]),
            style_refs: BTreeMap::from([
                ("fill".to_owned(), "SurfaceFill".to_owned()),
                ("effect".to_owned(), "Elevation1".to_owned()),
            ]),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        stretch_child_id.clone(),
        NodeRecord {
            id: stretch_child_id.clone(),
            source_id: Some(SourceId::new("board.stretch-child").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Rectangle,
            name: "StretchChild".to_owned(),
            width: 100.0,
            height: 40.0,
            layout_sizing_v: SizingMode::Fill,
            ..Default::default()
        },
    );

    doc.nodes.insert(
        group_id.clone(),
        NodeRecord {
            id: group_id.clone(),
            source_id: Some(SourceId::new("board.group").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Group,
            name: "MyGroup".to_owned(),
            width: 50.0,
            height: 50.0,
            ..Default::default()
        },
    );

    // Multi-stack fills (all 4 gradients + solid with token_ref), multi-stack strokes, multi-stack effects
    let stops = vec![
        GradientStop {
            position: 0.0,
            color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            token_ref: Some("Theme/brand".to_owned()),
        },
        GradientStop {
            position: 1.0,
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            token_ref: None,
        },
    ];
    doc.nodes.insert(
        rect_id.clone(),
        NodeRecord {
            id: rect_id.clone(),
            source_id: Some(SourceId::new("board.rect").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Rectangle,
            name: "RichRect".to_owned(),
            width: 200.0,
            height: 120.0,
            opacity: 0.85,
            locked: true,
            is_mask: true,
            mask_kind: Some(MaskKind::Vector),
            constraints: Constraints {
                horizontal: ConstraintAxis::Stretch,
                vertical: ConstraintAxis::Center,
            },
            corner_radii: CornerRadii {
                top_left: 4.0,
                top_right: 8.0,
                bottom_right: 12.0,
                bottom_left: 16.0,
            },
            corner_smoothing: 0.6,
            fills: vec![
                Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color: ColorRgba::new(0.2, 0.5, 1.0, 1.0),
                        token_ref: Some("Theme/brand".to_owned()),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.9,
                    blend_mode: BlendMode::Multiply,
                    kind: PaintKind::GradientLinear {
                        stops: stops.clone(),
                        transform: Transform2D::identity(),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.8,
                    blend_mode: BlendMode::Screen,
                    kind: PaintKind::GradientRadial {
                        stops: stops.clone(),
                        transform: Transform2D::identity(),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.7,
                    blend_mode: BlendMode::Overlay,
                    kind: PaintKind::GradientAngular {
                        stops: stops.clone(),
                        transform: Transform2D::identity(),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.6,
                    blend_mode: BlendMode::Darken,
                    kind: PaintKind::GradientDiamond {
                        stops,
                        transform: Transform2D::identity(),
                    },
                },
            ],
            strokes: vec![
                Stroke {
                    paint: Paint {
                        visible: true,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        kind: PaintKind::Solid {
                            color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                            token_ref: None,
                        },
                    },
                    weight: 2.0,
                    align: StrokeAlign::Outside,
                    cap: StrokeCap::Round,
                    join: StrokeJoin::Bevel,
                    miter_limit: 8.0,
                    dash_pattern: vec![4.0, 2.0],
                },
                Stroke {
                    paint: Paint {
                        visible: true,
                        opacity: 0.5,
                        blend_mode: BlendMode::Overlay,
                        kind: PaintKind::Solid {
                            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                            token_ref: None,
                        },
                    },
                    weight: 2.0,
                    align: StrokeAlign::Outside,
                    cap: StrokeCap::Round,
                    join: StrokeJoin::Bevel,
                    miter_limit: 8.0,
                    dash_pattern: vec![4.0, 2.0],
                },
            ],
            stroke_weights: Some(StrokeWeights {
                top: 1.0,
                right: 2.0,
                bottom: 3.0,
                left: 4.0,
            }),
            effects: vec![
                Effect {
                    visible: true,
                    blend_mode: BlendMode::Normal,
                    kind: EffectKind::DropShadow {
                        color: ColorRgba::new(0.0, 0.0, 0.0, 0.3),
                        offset_x: 2.0,
                        offset_y: 4.0,
                        radius: 8.0,
                        spread: 1.0,
                        show_shadow_behind_node: true,
                    },
                },
                Effect {
                    visible: true,
                    blend_mode: BlendMode::Multiply,
                    kind: EffectKind::InnerShadow {
                        color: ColorRgba::new(1.0, 1.0, 1.0, 0.2),
                        offset_x: 0.0,
                        offset_y: 1.0,
                        radius: 3.0,
                        spread: 0.5,
                    },
                },
                Effect {
                    visible: true,
                    blend_mode: BlendMode::Normal,
                    kind: EffectKind::LayerBlur { radius: 4.0 },
                },
                Effect {
                    visible: true,
                    blend_mode: BlendMode::Normal,
                    kind: EffectKind::BackgroundBlur { radius: 16.0 },
                },
            ],
            variable_bindings: VariableBindings {
                fields: BTreeMap::from([(
                    "corner_radius".to_owned(),
                    "Theme/radius_md".to_owned(),
                )]),
            },
            ..Default::default()
        },
    );

    doc.nodes.insert(
        rrect_id.clone(),
        NodeRecord {
            id: rrect_id.clone(),
            source_id: Some(SourceId::new("board.rrect").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::RoundedRectangle,
            name: "Rounded".to_owned(),
            width: 80.0,
            height: 40.0,
            corner_radii: CornerRadii::uniform(10.0),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        ellipse_id.clone(),
        NodeRecord {
            id: ellipse_id.clone(),
            source_id: Some(SourceId::new("board.ellipse").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Ellipse,
            name: "Donut".to_owned(),
            width: 60.0,
            height: 60.0,
            ellipse_arc: Some(EllipseArc {
                start_angle: 0.25,
                end_angle: 4.5,
                inner_radius: 0.4,
            }),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        line_id.clone(),
        NodeRecord {
            id: line_id.clone(),
            source_id: Some(SourceId::new("board.line").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Line,
            name: "Divider".to_owned(),
            width: 100.0,
            height: 0.0,
            ..Default::default()
        },
    );

    doc.nodes.insert(
        poly_id.clone(),
        NodeRecord {
            id: poly_id.clone(),
            source_id: Some(SourceId::new("board.polygon").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Polygon,
            name: "Hexagon".to_owned(),
            width: 50.0,
            height: 50.0,
            polygon_sides: Some(6),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        star_id.clone(),
        NodeRecord {
            id: star_id.clone(),
            source_id: Some(SourceId::new("board.star").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Star,
            name: "Star5".to_owned(),
            width: 50.0,
            height: 50.0,
            polygon_sides: Some(5),
            star_inner_radius: Some(0.382),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        vector_id.clone(),
        NodeRecord {
            id: vector_id.clone(),
            source_id: Some(SourceId::new("board.vector").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Vector,
            name: "TrianglePath".to_owned(),
            width: 40.0,
            height: 40.0,
            vector: Some(VectorData {
                winding_rule: Some("ODD".to_owned()),
                path_commands: vec!["M 0 0 L 40 0 L 20 40 Z".to_owned()],
                network_blob_index: None,
                fill_geometry_blobs: Vec::new(),
                stroke_geometry_blobs: Vec::new(),
            }),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        bool_id.clone(),
        NodeRecord {
            id: bool_id.clone(),
            source_id: Some(SourceId::new("board.boolean").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::BooleanOperation,
            name: "XorShape".to_owned(),
            width: 40.0,
            height: 40.0,
            boolean_op: Some(BooleanOp::Exclude),
            ..Default::default()
        },
    );

    // Rich text with multi-byte UTF-8 / UTF-16 surrogate pair emoji
    let rich_content = "Hi 👋 world".to_owned();
    let world_start = rich_content.find("world").expect("world offset");
    let world_end = rich_content.len();
    doc.nodes.insert(
        text_id.clone(),
        NodeRecord {
            id: text_id.clone(),
            source_id: Some(SourceId::new("board.rich-text").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Text,
            name: "RichText".to_owned(),
            width: 240.0,
            height: 36.0,
            text: Some(TextData {
                content: rich_content,
                default_style: TextStyle {
                    font: FontSpec {
                        family: "Inter".to_owned(),
                        style: "Regular".to_owned(),
                        weight: 400,
                        italic: false,
                    },
                    font_size: 16.0,
                    line_height: LineHeight::Pixels(24.0),
                    letter_spacing: LetterSpacing::Pixels(0.5),
                    color: Some(ColorRgba::new(0.95, 0.96, 0.98, 1.0)),
                    color_token: None,
                    text_case: TextCase::Original,
                    decoration: TextDecoration::None,
                    opentype_features: BTreeMap::from([("LIGA".to_owned(), 1)]),
                },
                runs: vec![TextRun {
                    start: world_start,
                    end: world_end,
                    style: TextStyle {
                        font: FontSpec {
                            family: "Inter".to_owned(),
                            style: "Bold Italic".to_owned(),
                            weight: 700,
                            italic: true,
                        },
                        font_size: 20.0,
                        line_height: LineHeight::Percent(150.0),
                        letter_spacing: LetterSpacing::Percent(2.0),
                        color: Some(ColorRgba::new(0.2, 0.6, 1.0, 1.0)),
                        color_token: Some("Theme/brand".to_owned()),
                        text_case: TextCase::Upper,
                        decoration: TextDecoration::Underline,
                        opentype_features: BTreeMap::new(),
                    },
                }],
                align: TextAlign::Center,
                align_vertical: TextAlignVertical::Center,
                auto_resize: TextAutoResize::Height,
                paragraph_spacing: 8.0,
                paragraph_indent: 4.0,
                list_style: ListStyle::Unordered,
                max_lines: Some(3),
            }),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        comp_set_id.clone(),
        NodeRecord {
            id: comp_set_id.clone(),
            source_id: Some(SourceId::new("comp.button-set").expect("sid")),
            parent: Some(board_id.clone()),
            children: vec![comp_id.clone()],
            kind: NodeKind::ComponentSet,
            name: "ButtonSet".to_owned(),
            width: 200.0,
            height: 80.0,
            ..Default::default()
        },
    );

    doc.nodes.insert(
        comp_id.clone(),
        NodeRecord {
            id: comp_id.clone(),
            source_id: Some(SourceId::new("comp.button").expect("sid")),
            parent: Some(comp_set_id.clone()),
            children: vec![comp_label_id.clone()],
            kind: NodeKind::Component,
            name: "Variant=Primary".to_owned(),
            width: 120.0,
            height: 40.0,
            component_props: BTreeMap::from([(
                "Disabled".to_owned(),
                ComponentPropDef {
                    name: "Disabled".to_owned(),
                    prop_type: ComponentPropType::Boolean,
                    default_value: serde_json::Value::Bool(false),
                    variant_options: Vec::new(),
                },
            )]),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        comp_label_id.clone(),
        NodeRecord {
            id: comp_label_id.clone(),
            source_id: Some(SourceId::new("comp.button-label").expect("sid")),
            parent: Some(comp_id.clone()),
            kind: NodeKind::Text,
            name: "Label".to_owned(),
            width: 80.0,
            height: 20.0,
            text: Some(TextData {
                content: "Submit".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        inst_id.clone(),
        NodeRecord {
            id: inst_id.clone(),
            source_id: Some(SourceId::new("board.button-inst").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Instance,
            name: "SubmitButton".to_owned(),
            width: 120.0,
            height: 40.0,
            component_id: Some(comp_id.clone()),
            instance_overrides: vec![InstanceOverride {
                target_path: comp_label_id.as_str().to_owned(),
                value: OverrideValue::Text("Save Now".to_owned()),
            }],
            ..Default::default()
        },
    );

    doc.nodes.insert(
        icon_id.clone(),
        NodeRecord {
            id: icon_id.clone(),
            source_id: Some(SourceId::new("board.icon").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Icon,
            name: "OrbitIcon".to_owned(),
            width: 20.0,
            height: 20.0,
            icon_name: Some("orbit".to_owned()),
            ..Default::default()
        },
    );

    doc.nodes.insert(
        image_id.clone(),
        NodeRecord {
            id: image_id.clone(),
            source_id: Some(SourceId::new("board.image").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Image,
            name: "HeroPhoto".to_owned(),
            width: 300.0,
            height: 200.0,
            image_asset: Some(img_hash.to_owned()),
            fills: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Image {
                    asset_hash: img_hash.to_owned(),
                    scale_mode: ImageScaleMode::Crop,
                    image_transform: Some(Transform2D::identity()),
                    scaling_factor: 1.5,
                    filters: Some(ImageFilters {
                        exposure: 0.2,
                        contrast: 0.5,
                        saturation: -0.1,
                        temperature: 0.15,
                        tint: 0.05,
                        highlights: 0.1,
                        shadows: -0.2,
                    }),
                },
            }],
            ..Default::default()
        },
    );

    (doc, assets)
}

#[test]
fn comprehensive_roundtrip_and_interop_quirks() {
    let compiler = KiwiFigCompiler::new();
    let (doc, assets) = build_comprehensive_document();

    let fig1 = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile comprehensive doc");
    let fig2 = compiler
        .compile_fig(&doc, &assets, None)
        .expect("second compile comprehensive doc");
    assert_eq!(sha256_hex(&fig1), sha256_hex(&fig2));

    // Verify wire-level Figma interop quirks directly in the decoded Kiwi message
    let zip = read_zip_archive(&fig1).expect("read compiled zip");
    assert!(zip.contains_key("canvas.fig"));
    assert!(zip.contains_key("meta.json"));
    assert!(zip.contains_key("thumbnail.png"));
    assert!(zip.contains_key("images/0123456789abcdef0123456789abcdef01234567"));

    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode container");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    let ncs = msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges");

    let board_nc = ncs
        .iter()
        .find(|nc| nc.field("name").and_then(KiwiValue::as_str) == Some("Dashboard"))
        .expect("board NC");
    assert_eq!(
        board_nc
            .field("frameMaskDisabled")
            .and_then(KiwiValue::as_bool),
        Some(false)
    );
    assert_eq!(
        board_nc
            .field("stackCounterAlignItems")
            .and_then(KiwiValue::as_str),
        Some("MIN")
    );
    assert_eq!(
        board_nc
            .field("stackCounterSizing")
            .and_then(KiwiValue::as_str),
        Some("RESIZE_TO_FIT_WITH_IMPLICIT_SIZE")
    );
    assert!(
        board_nc
            .field("stackCounterSpacing")
            .and_then(KiwiValue::as_f32)
            .is_some_and(f32::is_nan),
        "counter_axis_spacing: None must encode as NaN sentinel on wire"
    );

    let stretch_nc = ncs
        .iter()
        .find(|nc| nc.field("name").and_then(KiwiValue::as_str) == Some("StretchChild"))
        .expect("stretch child NC");
    assert_eq!(
        stretch_nc
            .field("stackChildAlignSelf")
            .and_then(KiwiValue::as_str),
        Some("STRETCH")
    );

    // Re-import and assert lossless semantic round-trip
    let (rt_doc, rt_assets) = compiler
        .import_fig(&fig1)
        .expect("reimport comprehensive fig");
    assert_eq!(rt_doc.color_profile, DocumentColorProfile::DisplayP3);
    assert_eq!(rt_assets.blobs.len(), 1);
    assert!(
        rt_assets
            .get("0123456789abcdef0123456789abcdef01234567")
            .is_some()
    );

    let rt_board = rt_doc
        .nodes
        .get(&NodeId::new("board.root"))
        .expect("rt board");
    assert!(rt_board.clips_content);
    assert!(rt_board.is_artboard);
    assert_eq!(rt_board.layout_sizing_h, SizingMode::Hug);
    let rt_al = rt_board.auto_layout.as_ref().expect("rt auto layout");
    assert_eq!(rt_al.counter_axis_spacing, None);
    assert!(rt_al.wrap);
    assert!(rt_al.reverse_z_index);
    assert!(rt_al.strokes_included_in_layout);
    assert_eq!(
        rt_board.pinned_modes.get("Theme").map(String::as_str),
        Some("light")
    );
    assert_eq!(
        rt_board.style_refs.get("fill").map(String::as_str),
        Some("SurfaceFill")
    );
    assert_eq!(
        rt_board.style_refs.get("effect").map(String::as_str),
        Some("Elevation1")
    );

    let rt_stretch = rt_doc
        .nodes
        .get(&NodeId::new("board.stretch-child"))
        .expect("rt stretch child");
    assert_eq!(rt_stretch.align_self, Some(Align::Stretch));

    let rt_group = rt_doc
        .nodes
        .get(&NodeId::new("board.group"))
        .expect("rt group");
    assert_eq!(rt_group.kind, NodeKind::Group);

    let rt_rect = rt_doc
        .nodes
        .get(&NodeId::new("board.rect"))
        .expect("rt rect");
    assert_eq!(rt_rect.fills.len(), 5);
    assert!(matches!(
        rt_rect.fills[0].kind,
        PaintKind::Solid {
            token_ref: Some(_),
            ..
        }
    ));
    assert!(matches!(
        rt_rect.fills[1].kind,
        PaintKind::GradientLinear { .. }
    ));
    assert!(matches!(
        rt_rect.fills[2].kind,
        PaintKind::GradientRadial { .. }
    ));
    assert!(matches!(
        rt_rect.fills[3].kind,
        PaintKind::GradientAngular { .. }
    ));
    assert!(matches!(
        rt_rect.fills[4].kind,
        PaintKind::GradientDiamond { .. }
    ));
    assert_eq!(rt_rect.strokes.len(), 2);
    assert!(rt_rect.stroke_weights.is_some());
    assert_eq!(rt_rect.effects.len(), 4);
    assert!(
        matches!(rt_rect.effects[3].kind, EffectKind::BackgroundBlur { radius } if (radius - 16.0).abs() < 1e-3)
    );
    assert_eq!(
        rt_rect
            .variable_bindings
            .fields
            .get("corner_radius")
            .map(String::as_str),
        Some("Theme/radius_md")
    );

    // Check all 19 blend modes survived
    let expected_blends = [
        BlendMode::PassThrough,
        BlendMode::Normal,
        BlendMode::Darken,
        BlendMode::Multiply,
        BlendMode::LinearBurn,
        BlendMode::ColorBurn,
        BlendMode::Lighten,
        BlendMode::Screen,
        BlendMode::LinearDodge,
        BlendMode::ColorDodge,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ];
    for (idx, expected) in expected_blends.iter().enumerate() {
        let nid = NodeId::new(format!("blend.m{idx}"));
        let n = rt_doc.nodes.get(&nid).expect("blend node");
        assert_eq!(n.blend_mode, *expected, "blend mode {idx} mismatch");
    }

    // Check UTF-8 <-> UTF-16 TextRun offsets around surrogate-pair emoji
    let rt_text = rt_doc
        .nodes
        .get(&NodeId::new("board.rich-text"))
        .expect("rt text");
    let rt_td = rt_text.text.as_ref().expect("rt text data");
    assert_eq!(rt_td.content, "Hi 👋 world");
    assert_eq!(rt_td.runs.len(), 1);
    let run = &rt_td.runs[0];
    assert_eq!(&rt_td.content[run.start..run.end], "world");
    assert_eq!(utf8_offset_to_utf16(&rt_td.content, run.start), 6);
    assert_eq!(utf16_offset_to_utf8(&rt_td.content, 6), run.start);
    assert_eq!(run.style.font.weight, 700);
    assert!(run.style.font.italic);
    assert_eq!(run.style.text_case, TextCase::Upper);
    assert_eq!(run.style.decoration, TextDecoration::Underline);
    assert_eq!(rt_td.list_style, ListStyle::Unordered);
    assert_eq!(rt_td.max_lines, Some(3));

    // Check shapes, components, variables, styles
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.ellipse")].kind,
        NodeKind::Ellipse
    );
    assert!(
        rt_doc.nodes[&NodeId::new("board.ellipse")]
            .ellipse_arc
            .is_some()
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.polygon")].polygon_sides,
        Some(6)
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.star")].polygon_sides,
        Some(5)
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.boolean")].boolean_op,
        Some(BooleanOp::Exclude)
    );
    assert!(
        !rt_doc.nodes[&NodeId::new("board.vector")]
            .vector
            .as_ref()
            .expect("vec")
            .path_commands
            .is_empty()
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("comp.button-set")].kind,
        NodeKind::ComponentSet
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("comp.button")].kind,
        NodeKind::Component
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.button-inst")].component_id,
        Some(NodeId::new("comp.button"))
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.button-inst")]
            .instance_overrides
            .len(),
        1
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.icon")].kind,
        NodeKind::Icon
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.icon")]
            .icon_name
            .as_deref(),
        Some("orbit")
    );
    assert_eq!(
        rt_doc.nodes[&NodeId::new("board.image")].kind,
        NodeKind::Image
    );

    let rt_col = rt_doc.collections.get("Theme").expect("Theme collection");
    assert_eq!(rt_col.modes.len(), 2);
    assert_eq!(rt_col.variables.len(), 5);
    assert!(matches!(
        rt_col.variables["brand_alias"].values_by_mode.get("dark"),
        Some(VariableValue::Alias { collection, name }) if collection == "Theme" && name == "brand"
    ));
    assert!(rt_doc.styles.contains_key("SurfaceFill"));
    assert!(rt_doc.styles.contains_key("Elevation1"));
}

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
            bytes: b"synthetic-font-bytes-for-digest".to_vec(),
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
                    text: "Hi 👋".to_owned(),
                    x: 0.0,
                    width: 64.0,
                    glyphs: vec![
                        PositionedGlyph {
                            glyph_id: 43,
                            x: 0.0,
                            y: 18.0,
                            x_advance: 10.0,
                            cluster: 0,
                        },
                        PositionedGlyph {
                            glyph_id: 76,
                            x: 10.0,
                            y: 18.0,
                            x_advance: 5.0,
                            cluster: 1,
                        },
                        PositionedGlyph {
                            glyph_id: 99,
                            x: 20.0,
                            y: 18.0,
                            x_advance: 16.0,
                            cluster: 3,
                        },
                    ],
                }],
                truncated: false,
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
    assert!(dt_snap.raw_json.get("baselines").is_some());
    assert!(dt_snap.raw_json.get("fontMetaData").is_some());
}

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
        preserved: Some(preserved),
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
                        raw: serde_json::json!({
                            "type": "PATTERN",
                            "scale": 2.0,
                            "spacing": 4.0
                        }),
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
                    raw: serde_json::json!({
                        "type": "GLASS",
                        "radius": 6.0,
                        "refractionRadius": 12.0
                    }),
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
    assert!(matches!(rt_exotic.fills[0].kind, PaintKind::Pattern { .. }));
    assert!(matches!(
        &rt_exotic.fills[1].kind,
        PaintKind::Video { video_hash, poster_hash }
            if video_hash == "aabbccddeeff00112233445566778899aabbccdd"
            && poster_hash.as_deref() == Some("1122334455667788990011223344556677889900")
    ));
    assert!(matches!(
        &rt_exotic.effects[0].kind,
        EffectKind::Exotic { kind, .. } if kind == "GLASS"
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
fn security_limits_and_malformed_inputs_never_panic() {
    let compiler = KiwiFigCompiler::new();

    // 1. Oversized input > MAX_FIG_INPUT_BYTES
    let oversized = vec![0_u8; MAX_FIG_INPUT_BYTES + 1];
    assert!(matches!(
        compiler.import_fig(&oversized),
        Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            ..
        })
    ));

    // Oversized Zstd window header: exp=14 => 1 << 24 = 16 MiB > MAX_ZSTD_WINDOW_BYTES (8 MiB).
    let bad_zstd_window = [0x28_u8, 0xb5, 0x2f, 0xfd, 0x00, 14 << 3];
    assert!(matches!(
        validate_zstd_frame_header(
            &bad_zstd_window,
            MAX_ZSTD_WINDOW_BYTES,
            MAX_KIWI_DECOMPRESSED_BYTES
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZSTD_WINDOW_BYTES",
            ..
        })
    ));

    // Embed bad zstd window as chunk 1 of a fig-kiwi container
    let schema_deflated = compress_raw_deflate(KIWI_SCHEMA_BIN).expect("deflate schema");
    let mut bad_container = Vec::new();
    bad_container.extend_from_slice(b"fig-kiwi");
    bad_container.extend_from_slice(&FIG_KIWI_DEFAULT_VERSION.to_le_bytes());
    bad_container.extend_from_slice(&(schema_deflated.len() as u32).to_le_bytes());
    bad_container.extend_from_slice(&schema_deflated);
    bad_container.extend_from_slice(&(bad_zstd_window.len() as u32).to_le_bytes());
    bad_container.extend_from_slice(&bad_zstd_window);
    assert!(matches!(
        compiler.import_fig(&bad_container),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZSTD_WINDOW_BYTES",
            ..
        })
    ));

    // 3. ZIP bomb (> MAX_ZIP_UNCOMPRESSED_BYTES)
    let bomb_raw = vec![0_u8; MAX_ZIP_UNCOMPRESSED_BYTES + 4096];
    let mut bomb_entries = BTreeMap::new();
    bomb_entries.insert(
        "canvas.fig".to_owned(),
        ZipWriteEntry {
            data: bomb_raw,
            deflate: true,
        },
    );
    let bomb_zip = write_zip_archive(&bomb_entries).expect("write bomb zip");
    assert!(bomb_zip.len() < MAX_FIG_INPUT_BYTES);
    assert!(matches!(
        read_zip_archive(&bomb_zip),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
            ..
        })
    ));

    // 4. ZIP entry count > MAX_ZIP_ENTRIES (crafted EOCD declaring MAX_ZIP_ENTRIES + 1)
    let mut many_entries_zip = Vec::new();
    many_entries_zip.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u16.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u16.to_le_bytes());
    let over_count = (MAX_ZIP_ENTRIES + 1) as u16;
    many_entries_zip.extend_from_slice(&over_count.to_le_bytes());
    many_entries_zip.extend_from_slice(&over_count.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u32.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u32.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u16.to_le_bytes());
    assert!(matches!(
        read_zip_archive(&many_entries_zip),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_ENTRIES",
            ..
        })
    ));

    // 5. Truncated / corrupt Kiwi streams & containers return Err without panicking
    let corrupt_samples: &[&[u8]] = &[
        b"",
        b"not-a-fig-file",
        b"fig-kiwi",
        b"fig-kiwi\x65\x00\x00\x00\xff\xff\xff\x7f",
        b"PK\x03\x04truncated",
    ];
    for sample in corrupt_samples {
        assert!(matches!(
            compiler.import_fig(sample),
            Err(DesignError::Codec(_) | DesignError::LimitExceeded { .. })
        ));
    }

    // Corrupt varint / unterminated string / truncated byte array
    let mut r_varint = ByteReader::new(&[0xff, 0xff, 0xff, 0xff, 0xff]);
    assert!(matches!(
        r_varint.read_var_uint(),
        Err(DesignError::Codec(_))
    ));

    let mut r_str = ByteReader::new(b"unterminated");
    assert!(matches!(r_str.read_string(), Err(DesignError::Codec(_))));

    let mut r_arr = ByteReader::new(&[100, 1, 2, 3]);
    assert!(matches!(
        r_arr.read_byte_array(),
        Err(DesignError::Codec(_))
    ));

    // Malicious huge array length inside Kiwi Message must fail cleanly without OOM
    let schema = default_fig_schema();
    // Field 4 = nodeChanges (NodeChange[]), followed by varuint 0x0fffffff (268M elements)
    let malicious_msg = [4_u8, 0xff, 0xff, 0xff, 0x7f];
    assert!(matches!(
        decode_message(schema, "Message", &malicious_msg),
        Err(DesignError::Codec(_) | DesignError::LimitExceeded { .. })
    ));

    // Container round-trip sanity check
    let encoded_container =
        encode_fig_container(FigContainerKind::Design, 101, KIWI_SCHEMA_BIN, &[0_u8])
            .expect("encode container");
    let decoded_container = decode_fig_container(&encoded_container).expect("decode container");
    assert_eq!(decoded_container.version, 101);
    assert_eq!(decoded_container.schema_raw, KIWI_SCHEMA_BIN);
    assert_eq!(decoded_container.data_raw, vec![0_u8]);
}
