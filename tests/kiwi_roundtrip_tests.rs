#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use cosmic_text::skrifa::{FontRef, MetadataProvider};
use sha2::{Digest, Sha256};

use akort_design::error::DesignError;
use akort_design::fixtures::{INTER_FONT_TTF, KIWI_SCHEMA_BIN, openpencil_golden_fig_bytes};
use akort_design::ir::{
    AkDesignDocument, Align, AssetSnapshot, AssetStore, AutoLayout, BlendMode, BooleanOp,
    ColorRgba, CompiledGeometry, ComponentPropDef, ComponentPropType, ConstraintAxis, Constraints,
    CornerRadii, DocumentColorProfile, Effect, EffectKind, EllipseArc, FontFaceData, FontSpec,
    GradientStop, GridPlacement, GridTrack, ImageFilters, ImageScaleMode, InstanceOverride,
    Justify, LayoutBox, LayoutMode, LetterSpacing, LineHeight, ListStyle, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding, PageMeta, Paint, PaintKind,
    PluginDataRecord, PositionedGlyph, PreparedRenderData, PreservedFigData, RawBlobRef,
    ShapedGlyphRun, ShapedText, SharedStyle, SharedStyleKind, SizingMode, SourceId, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights, TextAlign, TextAlignVertical,
    TextAutoResize, TextCase, TextData, TextDecoration, TextMetrics, TextRun, TextStyle,
    Transform2D, VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue, VectorData, WireGuid,
};
use akort_design::kiwi::{
    ByteReader, ByteWriter, FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiDef, KiwiDefKind,
    KiwiField, KiwiFieldType, KiwiFigCompiler, KiwiSchema, KiwiValue, ZipWriteEntry,
    compile_fig_with_budget, compress_raw_deflate, decode_binary_schema,
    decode_binary_schema_with_budget, decode_commands_blob, decode_fig_container,
    decode_fig_container_with_budget, decode_message, decode_message_with_budget,
    decompress_zstd_with_budget, default_fig_schema, encode_binary_schema, encode_fig_container,
    encode_message, import_fig_with_budget, kiwi_to_json, read_zip_archive, utf8_offset_to_utf16,
    utf16_offset_to_utf8, validate_zstd_frame_header, write_zip_archive,
};
use akort_design::layout::{build_local_transform2d, transform_point_2d};
use akort_design::limits::{
    MAX_FIG_INPUT_BYTES, MAX_KIWI_DECOMPRESSED_BYTES, MAX_NODE_CHANGES, MAX_ZIP_ENTRIES,
    MAX_ZIP_UNCOMPRESSED_BYTES, MAX_ZSTD_WINDOW_BYTES, RequestMemoryBudget,
};
use akort_design::split_io::populate_baseline_digests;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::{FigCompiler, TextShaper};
use akort_design::vcs::validate_document_invariants;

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
                ..VectorData::default()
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
    let expected_img_sha =
        sha256_hex(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4]);
    assert_eq!(rt_assets.blobs.len(), 1);
    assert!(rt_assets.get(&expected_img_sha).is_some());
    assert_eq!(
        rt_doc
            .preserved
            .as_ref()
            .and_then(|p| p
                .asset_wire_to_sha256
                .get("0123456789abcdef0123456789abcdef01234567"))
            .map(String::as_str),
        Some(expected_img_sha.as_str())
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

const KITCHEN_SINK_FIG_BYTES: &[u8] = include_bytes!("fixtures/kitchen_sink.fig");

type DecodedFigParts = (BTreeMap<(u32, u32), Vec<serde_json::Value>>, Vec<Vec<u8>>);

fn decode_fig_message_parts(fig_bytes: &[u8]) -> DecodedFigParts {
    let zip = read_zip_archive(fig_bytes).expect("read fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    let mut by_guid: BTreeMap<(u32, u32), Vec<serde_json::Value>> = BTreeMap::new();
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
        by_guid.entry(key).or_default().push(kiwi_to_json(nc));
    }
    let blobs = msg
        .field("blobs")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|b| {
                    b.field("bytes")
                        .and_then(KiwiValue::as_bytes)
                        .unwrap_or(&[])
                        .to_vec()
                })
                .collect()
        })
        .unwrap_or_default();
    (by_guid, blobs)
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
    assert!(!preserved.raw_node_changes.is_empty());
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

fn schema_with_shared_plugin_data() -> (KiwiSchema, Vec<u8>) {
    let mut ext_schema = default_fig_schema().clone();
    let entry_def_idx = ext_schema.defs.len();
    let entry_fields = vec![
        KiwiField {
            name: "namespace".to_owned(),
            field_type: Some(KiwiFieldType::String),
            is_array: false,
            value: 1,
        },
        KiwiField {
            name: "key".to_owned(),
            field_type: Some(KiwiFieldType::String),
            is_array: false,
            value: 2,
        },
        KiwiField {
            name: "value".to_owned(),
            field_type: Some(KiwiFieldType::String),
            is_array: false,
            value: 3,
        },
    ];
    ext_schema.defs.push(KiwiDef {
        name: "SharedPluginDataEntry".to_owned(),
        kind: KiwiDefKind::Message,
        fields: entry_fields,
        fields_by_id: BTreeMap::from([(1, 0), (2, 1), (3, 2)]),
        fields_by_name: BTreeMap::from([
            ("namespace".to_owned(), 0),
            ("key".to_owned(), 1),
            ("value".to_owned(), 2),
        ]),
        enum_by_value: BTreeMap::new(),
        enum_by_name: BTreeMap::new(),
    });
    ext_schema
        .defs_by_name
        .insert("SharedPluginDataEntry".to_owned(), entry_def_idx);
    let nc_def_idx = ext_schema.defs_by_name["NodeChange"];
    let nc_def = &mut ext_schema.defs[nc_def_idx];
    let next_fid = nc_def.fields_by_id.keys().next_back().copied().unwrap_or(0) + 1;
    let new_field_idx = nc_def.fields.len();
    nc_def.fields.push(KiwiField {
        name: "sharedPluginData".to_owned(),
        field_type: Some(KiwiFieldType::Named("SharedPluginDataEntry".to_owned())),
        is_array: true,
        value: next_fid,
    });
    nc_def.fields_by_id.insert(next_fid, new_field_idx);
    nc_def
        .fields_by_name
        .insert("sharedPluginData".to_owned(), new_field_idx);
    let ext_schema_raw = encode_binary_schema(&ext_schema).expect("encode extended schema");
    (ext_schema, ext_schema_raw)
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
        ("name".to_owned(), KiwiValue::String("ExtRect".to_owned())),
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
        (
            "sharedPluginData".to_owned(),
            KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([
                (
                    "namespace".to_owned(),
                    KiwiValue::String("ext_ns".to_owned()),
                ),
                ("key".to_owned(), KiwiValue::String("k".to_owned())),
                ("value".to_owned(), KiwiValue::String("v".to_owned())),
            ]))]),
        ),
    ]));
    let ext_msg = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID".to_owned(), KiwiValue::Uint(0)),
        ("ackID".to_owned(), KiwiValue::Uint(0)),
        (
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![doc_nc.clone(), page_nc.clone(), rect_nc]),
        ),
    ]));
    let ext_data = encode_message(&ext_schema, "Message", &ext_msg).expect("encode ext msg");
    let ext_container = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        &ext_schema_raw,
        &ext_data,
    )
    .expect("encode ext container");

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
    let map_rect_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 2)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        ("name".to_owned(), KiwiValue::String("MapRect".to_owned())),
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
        (
            "sharedPluginData".to_owned(),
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
        ),
    ]));
    let map_msg = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID".to_owned(), KiwiValue::Uint(0)),
        ("ackID".to_owned(), KiwiValue::Uint(0)),
        (
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![doc_nc.clone(), page_nc.clone(), map_rect_nc]),
        ),
    ]));
    let map_data = encode_message(&map_schema, "Message", &map_msg).expect("encode map msg");
    let map_container = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        &map_schema_raw,
        &map_data,
    )
    .expect("encode map container");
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
    let pid_rect_nc = KiwiValue::Object(BTreeMap::from([
        ("guid".to_owned(), make_guid(1, 2)),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("RECTANGLE")),
        (
            "name".to_owned(),
            KiwiValue::String("PidMapRect".to_owned()),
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
                ("x".to_owned(), KiwiValue::Float(50.0)),
                ("y".to_owned(), KiwiValue::Float(50.0)),
            ])),
        ),
        (
            "sharedPluginData".to_owned(),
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
        ),
    ]));
    let pid_msg = KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID".to_owned(), KiwiValue::Uint(0)),
        ("ackID".to_owned(), KiwiValue::Uint(0)),
        (
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![doc_nc, page_nc, pid_rect_nc]),
        ),
    ]));
    let pid_data = encode_message(&pid_schema, "Message", &pid_msg).expect("encode pid msg");
    let pid_container = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        &pid_schema_raw,
        &pid_data,
    )
    .expect("encode pid container");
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

#[test]
fn wire_image_keys_and_canonical_sha256_roundtrip() {
    let compiler = KiwiFigCompiler::new();
    let orig_zip = read_zip_archive(KITCHEN_SINK_FIG_BYTES).expect("read kitchen_sink zip");
    let expected_wire_keys = [
        "9b1f8ae5dc491fccb258bcde1ac4b15bc894c000",
        "b49f5829a7232be67014b7acfda03c3179a74b1a",
        "4e73d7a82f994080d9869d91e33de47b48a456cc",
    ];

    let (mut doc, assets) = compiler
        .import_fig(KITCHEN_SINK_FIG_BYTES)
        .expect("import kitchen_sink");
    let preserved = doc.preserved.as_ref().expect("preserved");

    for wire_key in expected_wire_keys {
        let orig_bytes = &orig_zip[&format!("images/{wire_key}")];
        let expected_sha = sha256_hex(orig_bytes);
        assert_eq!(expected_sha.len(), 64);
        assert_eq!(
            preserved
                .asset_wire_to_sha256
                .get(wire_key)
                .map(String::as_str),
            Some(expected_sha.as_str())
        );
        assert_eq!(assets.get(&expected_sha), Some(orig_bytes.as_slice()));
        assert_eq!(assets.meta[&expected_sha].sha256, expected_sha);
    }

    // Verify image-fill nodes in IR reference the canonical 64-hex SHA-256 digest.
    let png_node_id = doc
        .nodes
        .values()
        .find(|n| n.name == "image-fill-png")
        .expect("image-fill-png node")
        .id
        .clone();
    let png_expected_sha = sha256_hex(&orig_zip["images/9b1f8ae5dc491fccb258bcde1ac4b15bc894c000"]);
    let png_paint_hash = doc.nodes[&png_node_id]
        .fills
        .iter()
        .find_map(|p| match &p.kind {
            PaintKind::Image { asset_hash, .. } => Some(asset_hash.clone()),
            _ => None,
        })
        .expect("image paint");
    assert_eq!(png_paint_hash, png_expected_sha);

    // Edit image-fill-png so export synthesizes its NodeChange (not verbatim raw_node_changes).
    doc.nodes.get_mut(&png_node_id).expect("png node").opacity = 0.85;
    let compiled = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile kitchen_sink after image node edit");

    let comp_zip = read_zip_archive(&compiled).expect("read compiled zip");
    for wire_key in expected_wire_keys {
        assert_eq!(
            comp_zip.get(&format!("images/{wire_key}")),
            orig_zip.get(&format!("images/{wire_key}")),
            "compiled ZIP must preserve original 40-hex wire image key {wire_key}"
        );
    }

    let container = decode_fig_container(&comp_zip["canvas.fig"]).expect("decode container");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    let png_nc = msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges")
        .iter()
        .find(|nc| nc.field("name").and_then(KiwiValue::as_str) == Some("image-fill-png"))
        .expect("compiled image-fill-png NC");
    let wire_hash_hex = png_nc
        .field("fillPaints")
        .and_then(KiwiValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|p| p.field("image"))
        .and_then(|img| img.field("hash"))
        .and_then(KiwiValue::as_bytes)
        .map(hex::encode)
        .expect("compiled paint.image.hash");
    assert_eq!(wire_hash_hex, "9b1f8ae5dc491fccb258bcde1ac4b15bc894c000");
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
            root_children: vec![text_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        text_id.clone(),
        NodeRecord {
            id: text_id.clone(),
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

fn extract_wire_transform(nc: &serde_json::Value) -> Transform2D {
    let t = nc
        .get("transform")
        .and_then(serde_json::Value::as_object)
        .expect("wire transform object");
    let f = |k: &str| t.get(k).and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32;
    Transform2D {
        m00: f("m00"),
        m01: f("m01"),
        m02: f("m02"),
        m10: f("m10"),
        m11: f("m11"),
        m12: f("m12"),
    }
}

fn assert_corners_match_wire_and_layout(
    authored: &NodeRecord,
    imported: &NodeRecord,
    wire: Transform2D,
) {
    assert!((imported.transform.m00 - 1.0).abs() < 1e-4);
    assert!(imported.transform.m01.abs() < 1e-4);
    assert!(imported.transform.m10.abs() < 1e-4);
    assert!((imported.transform.m11 - 1.0).abs() < 1e-4);

    let authored_t = build_local_transform2d(
        authored.transform.m02,
        authored.transform.m12,
        authored.width,
        authored.height,
        authored,
    );
    let imported_t = build_local_transform2d(
        imported.transform.m02,
        imported.transform.m12,
        imported.width,
        imported.height,
        imported,
    );
    let corners = [
        (0.0, 0.0),
        (authored.width, 0.0),
        (authored.width, authored.height),
        (0.0, authored.height),
    ];
    for (px, py) in corners {
        let (ax, ay) = transform_point_2d(authored_t, px, py);
        let (wx, wy) = transform_point_2d(wire, px, py);
        let (ix, iy) = transform_point_2d(imported_t, px, py);
        assert!(
            (ax - wx).abs() < 1e-3 && (ay - wy).abs() < 1e-3,
            "wire corner ({wx}, {wy}) must match authored layout corner ({ax}, {ay}) for {}",
            authored.name
        );
        assert!(
            (ix - wx).abs() < 1e-3 && (iy - wy).abs() < 1e-3,
            "re-imported layout corner ({ix}, {iy}) must match wire corner ({wx}, {wy}) for {}",
            authored.name
        );
    }
}

#[test]
fn edited_geometry_parent_relative_transforms_flips_and_grid_roundtrip() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-geom");
    let parent_id = NodeId::new("frame.parent");
    let mid_id = NodeId::new("frame.mid");
    let child_id = NodeId::new("frame.child");
    let sparse_gc_id = NodeId::new("frame.sparse-gc");
    let flip_x_only_id = NodeId::new("shape.flip-x");
    let flip_y_only_id = NodeId::new("shape.flip-y");
    let both_flips_id = NodeId::new("shape.both-flips");
    let rot_fx_id = NodeId::new("shape.rot-fx");
    let rot_fy_id = NodeId::new("shape.rot-fy");
    let grid_id = NodeId::new("grid.board");
    let grid_item_id = NodeId::new("grid.item");

    let mut doc = AkDesignDocument {
        name: "Geometry and Grid".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            root_children: vec![
                parent_id.clone(),
                flip_x_only_id.clone(),
                flip_y_only_id.clone(),
                both_flips_id.clone(),
                rot_fx_id.clone(),
                rot_fy_id.clone(),
                grid_id.clone(),
            ],
        }],
        ..Default::default()
    };

    doc.nodes.insert(
        parent_id.clone(),
        NodeRecord {
            id: parent_id.clone(),
            source_id: Some(SourceId::new("frame.parent").expect("sid")),
            parent: Some(page_id.clone()),
            children: vec![child_id.clone(), mid_id.clone()],
            kind: NodeKind::Frame,
            name: "Parent".to_owned(),
            width: 300.0,
            height: 200.0,
            ..Default::default()
        },
    );
    doc.nodes.insert(
        child_id.clone(),
        NodeRecord {
            id: child_id.clone(),
            source_id: Some(SourceId::new("frame.child").expect("sid")),
            parent: Some(parent_id.clone()),
            kind: NodeKind::Rectangle,
            name: "Child".to_owned(),
            width: 80.0,
            height: 40.0,
            ..Default::default()
        },
    );
    doc.nodes.insert(
        mid_id.clone(),
        NodeRecord {
            id: mid_id.clone(),
            source_id: Some(SourceId::new("frame.mid").expect("sid")),
            parent: Some(parent_id.clone()),
            children: vec![sparse_gc_id.clone()],
            kind: NodeKind::Frame,
            name: "Mid".to_owned(),
            width: 150.0,
            height: 100.0,
            transform: Transform2D {
                m02: 20.0,
                m12: 10.0,
                ..Transform2D::identity()
            },
            ..Default::default()
        },
    );
    doc.nodes.insert(
        sparse_gc_id.clone(),
        NodeRecord {
            id: sparse_gc_id.clone(),
            source_id: Some(SourceId::new("frame.sparse-gc").expect("sid")),
            parent: Some(mid_id.clone()),
            kind: NodeKind::Rectangle,
            name: "SparseGrandchild".to_owned(),
            width: 40.0,
            height: 20.0,
            ..Default::default()
        },
    );
    let flip_x_node = NodeRecord {
        id: flip_x_only_id.clone(),
        source_id: Some(SourceId::new("shape.flip-x").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "FlipXOnly".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 20.0,
            m12: 30.0,
            ..Transform2D::identity()
        },
        rotation: 0.0,
        flip_x: true,
        flip_y: false,
        ..Default::default()
    };
    let flip_y_node = NodeRecord {
        id: flip_y_only_id.clone(),
        source_id: Some(SourceId::new("shape.flip-y").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "FlipYOnly".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 20.0,
            m12: 30.0,
            ..Transform2D::identity()
        },
        rotation: 0.0,
        flip_x: false,
        flip_y: true,
        ..Default::default()
    };
    let both_flips_node = NodeRecord {
        id: both_flips_id.clone(),
        source_id: Some(SourceId::new("shape.both-flips").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "BothFlipsRot".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 50.0,
            m12: 60.0,
            ..Transform2D::identity()
        },
        rotation: 15.0,
        flip_x: true,
        flip_y: true,
        ..Default::default()
    };
    let rot_fx_node = NodeRecord {
        id: rot_fx_id.clone(),
        source_id: Some(SourceId::new("shape.rot-fx").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "RotFlipX".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 15.0,
            m12: 25.0,
            ..Transform2D::identity()
        },
        rotation: 30.0,
        flip_x: true,
        flip_y: false,
        ..Default::default()
    };
    let rot_fy_node = NodeRecord {
        id: rot_fy_id.clone(),
        source_id: Some(SourceId::new("shape.rot-fy").expect("sid")),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "RotFlipY".to_owned(),
        width: 60.0,
        height: 40.0,
        transform: Transform2D {
            m02: 90.0,
            m12: 45.0,
            ..Transform2D::identity()
        },
        rotation: 20.0,
        flip_x: false,
        flip_y: true,
        ..Default::default()
    };
    doc.nodes
        .insert(flip_x_only_id.clone(), flip_x_node.clone());
    doc.nodes
        .insert(flip_y_only_id.clone(), flip_y_node.clone());
    doc.nodes
        .insert(both_flips_id.clone(), both_flips_node.clone());
    doc.nodes.insert(rot_fx_id.clone(), rot_fx_node.clone());
    doc.nodes.insert(rot_fy_id.clone(), rot_fy_node.clone());
    doc.nodes.insert(
        grid_id.clone(),
        NodeRecord {
            id: grid_id.clone(),
            source_id: Some(SourceId::new("grid.board").expect("sid")),
            parent: Some(page_id),
            children: vec![grid_item_id.clone()],
            kind: NodeKind::Frame,
            name: "GridBoard".to_owned(),
            width: 400.0,
            height: 200.0,
            auto_layout: Some(AutoLayout {
                mode: LayoutMode::Grid,
                gap: 12.0,
                counter_axis_spacing: Some(20.0),
                grid_columns: vec![
                    GridTrack::Fixed(120.0),
                    GridTrack::Fr(1.0),
                    GridTrack::Auto,
                    GridTrack::Hug,
                ],
                grid_rows: vec![GridTrack::Fixed(48.0), GridTrack::Fr(2.0)],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    doc.nodes.insert(
        grid_item_id.clone(),
        NodeRecord {
            id: grid_item_id.clone(),
            source_id: Some(SourceId::new("grid.item").expect("sid")),
            parent: Some(grid_id.clone()),
            kind: NodeKind::Rectangle,
            name: "GridItem".to_owned(),
            width: 100.0,
            height: 48.0,
            grid_placement: Some(GridPlacement {
                row: Some(2),
                col: Some(3),
                row_span: 1,
                col_span: 2,
            }),
            ..Default::default()
        },
    );

    let parent_occ = OccurrenceId::new(parent_id.as_str());
    let child_occ = parent_occ.child(child_id.as_str());
    let mid_occ = parent_occ.child(mid_id.as_str());
    let sparse_gc_occ = mid_occ.child(sparse_gc_id.as_str());
    // Intentionally omit `mid_occ` from `prepared.geometries` to verify sparse parent origin accumulation.
    let mut prepared = PreparedRenderData {
        invalidated_nodes: BTreeSet::from([
            parent_id.clone(),
            child_id.clone(),
            sparse_gc_id.clone(),
        ]),
        ..Default::default()
    };
    prepared.geometries.insert(
        parent_occ.clone(),
        CompiledGeometry {
            node_id: parent_occ,
            layout: LayoutBox {
                x: 100.0,
                y: 50.0,
                width: 300.0,
                height: 200.0,
                render_x: 100.0,
                render_y: 50.0,
                render_width: 300.0,
                render_height: 200.0,
            },
            derived_text: None,
        },
    );
    prepared.geometries.insert(
        child_occ.clone(),
        CompiledGeometry {
            node_id: child_occ,
            layout: LayoutBox {
                x: 130.0,
                y: 85.0,
                width: 80.0,
                height: 40.0,
                render_x: 130.0,
                render_y: 85.0,
                render_width: 80.0,
                render_height: 40.0,
            },
            derived_text: None,
        },
    );
    prepared.geometries.insert(
        sparse_gc_occ.clone(),
        CompiledGeometry {
            node_id: sparse_gc_occ,
            layout: LayoutBox {
                x: 135.0,
                y: 80.0,
                width: 40.0,
                height: 20.0,
                render_x: 135.0,
                render_y: 80.0,
                render_width: 40.0,
                render_height: 20.0,
            },
            derived_text: None,
        },
    );

    let fig1 = compiler
        .compile_fig(&doc, &AssetStore::new(), Some(&prepared))
        .expect("compile geometry & grid");
    let (wire_ncs, _) = decode_fig_message_parts(&fig1);
    let (mut rt1, _) = compiler.import_fig(&fig1).expect("import geometry & grid");

    // 1. Parent-relative coordinates (direct and sparse PreparedRenderData ancestor accumulation)
    let rt_parent = &rt1.nodes[&parent_id];
    let rt_child = &rt1.nodes[&child_id];
    let rt_sparse_gc = &rt1.nodes[&sparse_gc_id];
    assert!((rt_parent.transform.m02 - 100.0).abs() < 1e-3);
    assert!((rt_parent.transform.m12 - 50.0).abs() < 1e-3);
    assert!((rt_child.transform.m02 - 30.0).abs() < 1e-3);
    assert!((rt_child.transform.m12 - 35.0).abs() < 1e-3);
    assert!(
        (rt_sparse_gc.transform.m02 - 15.0).abs() < 1e-3
            && (rt_sparse_gc.transform.m12 - 20.0).abs() < 1e-3,
        "sparse PreparedRenderData must accumulate intermediate parent origin (100+20, 50+10)"
    );

    // 2. Transform/rotation/flip 4-corner alignment across wire, bounds.rs, and raster semantics
    let wire_by_name = |name: &str| {
        let nc = wire_ncs
            .values()
            .flatten()
            .find(|nc| nc.get("name").and_then(serde_json::Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("missing wire NC `{name}`"));
        extract_wire_transform(nc)
    };
    let wire_fx_only = wire_by_name("FlipXOnly");
    let wire_fy_only = wire_by_name("FlipYOnly");
    // Pure horizontal flip must keep box over [20, 80], not [-40, 20].
    let (fx0_x, fx0_y) = transform_point_2d(wire_fx_only, 0.0, 0.0);
    let (fx1_x, fx1_y) = transform_point_2d(wire_fx_only, 60.0, 40.0);
    assert!((fx0_x - 80.0).abs() < 1e-3 && (fx0_y - 30.0).abs() < 1e-3);
    assert!((fx1_x - 20.0).abs() < 1e-3 && (fx1_y - 70.0).abs() < 1e-3);
    // Pure vertical flip must keep box over [30, 70], not [-10, 30].
    let (fy0_x, fy0_y) = transform_point_2d(wire_fy_only, 0.0, 0.0);
    let (fy1_x, fy1_y) = transform_point_2d(wire_fy_only, 60.0, 40.0);
    assert!((fy0_x - 20.0).abs() < 1e-3 && (fy0_y - 70.0).abs() < 1e-3);
    assert!((fy1_x - 80.0).abs() < 1e-3 && (fy1_y - 30.0).abs() < 1e-3);

    assert_corners_match_wire_and_layout(&flip_x_node, &rt1.nodes[&flip_x_only_id], wire_fx_only);
    assert_corners_match_wire_and_layout(&flip_y_node, &rt1.nodes[&flip_y_only_id], wire_fy_only);
    let rt_both = &rt1.nodes[&both_flips_id];
    assert!(
        rt_both.flip_x && rt_both.flip_y,
        "authored flip_x && flip_y must round-trip without collapsing into pure rotation"
    );
    assert!((rt_both.rotation - 15.0).abs() < 1e-3);
    assert!((rt_both.transform.m02 - 50.0).abs() < 1e-3);
    assert!((rt_both.transform.m12 - 60.0).abs() < 1e-3);
    assert_corners_match_wire_and_layout(&both_flips_node, rt_both, wire_by_name("BothFlipsRot"));
    assert_corners_match_wire_and_layout(
        &rot_fx_node,
        &rt1.nodes[&rot_fx_id],
        wire_by_name("RotFlipX"),
    );
    assert_corners_match_wire_and_layout(
        &rot_fy_node,
        &rt1.nodes[&rot_fy_id],
        wire_by_name("RotFlipY"),
    );

    // 3. CSS Grid tracks, gaps, and child placement round-trip
    let rt_grid_al = rt1.nodes[&grid_id]
        .auto_layout
        .as_ref()
        .expect("grid auto_layout");
    assert_eq!(rt_grid_al.mode, LayoutMode::Grid);
    assert!((rt_grid_al.gap - 12.0).abs() < 1e-3);
    assert_eq!(rt_grid_al.counter_axis_spacing, Some(20.0));
    assert_eq!(
        rt_grid_al.grid_columns,
        vec![
            GridTrack::Fixed(120.0),
            GridTrack::Fr(1.0),
            GridTrack::Auto,
            GridTrack::Hug,
        ]
    );
    assert_eq!(
        rt_grid_al.grid_rows,
        vec![GridTrack::Fixed(48.0), GridTrack::Fr(2.0)]
    );
    assert_eq!(
        rt1.nodes[&grid_item_id].grid_placement,
        Some(GridPlacement {
            row: Some(2),
            col: Some(3),
            row_span: 1,
            col_span: 2,
        })
    );

    // 4. Saved geometry guard when prepared == None: editing translation/rotation bypasses stale saved_geometry
    {
        let child = rt1.nodes.get_mut(&child_id).expect("child");
        child.transform.m02 = 77.0;
        child.transform.m12 = 66.0;
        child.rotation = 45.0;
        // Also edit opacity on rot_fx_id and both_flips_id so they take the synthesized path without double-rotating.
        rt1.nodes.get_mut(&rot_fx_id).expect("rot_fx").opacity = 0.5;
        rt1.nodes
            .get_mut(&both_flips_id)
            .expect("both_flips")
            .opacity = 0.6;
    }
    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("compile edited translation/rotation without prepared");
    let (wire_ncs2, _) = decode_fig_message_parts(&fig2);
    let (rt2, _) = compiler.import_fig(&fig2).expect("reimport edited");
    let rt2_child = &rt2.nodes[&child_id];
    assert!((rt2_child.transform.m02 - 77.0).abs() < 1e-3);
    assert!((rt2_child.transform.m12 - 66.0).abs() < 1e-3);
    assert!((rt2_child.rotation - 45.0).abs() < 1e-3);
    let wire_rot_fx2 = extract_wire_transform(
        wire_ncs2
            .values()
            .flatten()
            .find(|nc| nc.get("name").and_then(serde_json::Value::as_str) == Some("RotFlipX"))
            .expect("RotFlipX wire NC 2"),
    );
    assert_corners_match_wire_and_layout(&rot_fx_node, &rt2.nodes[&rot_fx_id], wire_rot_fx2);
    let rt2_both = &rt2.nodes[&both_flips_id];
    assert!(rt2_both.flip_x && rt2_both.flip_y);
    assert!((rt2_both.rotation - 15.0).abs() < 1e-3);
    let wire_both2 = extract_wire_transform(
        wire_ncs2
            .values()
            .flatten()
            .find(|nc| nc.get("name").and_then(serde_json::Value::as_str) == Some("BothFlipsRot"))
            .expect("BothFlipsRot wire NC 2"),
    );
    assert_corners_match_wire_and_layout(&both_flips_node, rt2_both, wire_both2);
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

    // Simulate sync_back overwriting baseline_*_digests with the edited IR while keeping old raw_node_changes.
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
                root_children: vec![a_id.clone(), b_id.clone(), c_id.clone()],
            },
            PageMeta {
                id: page2_id.clone(),
                name: "Page 2".to_owned(),
                background: None,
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
    rt1.nodes.get_mut(&b_id).expect("b").parent = Some(p2_actual_id.clone());
    if let PaintKind::Solid { token_ref, .. } =
        &mut rt1.nodes.get_mut(&a_id).expect("a").fills[0].kind
    {
        *token_ref = Some("Palette.primary".to_owned());
    }

    // Inject an unmodeled raw field on A so we prove dot-qualified token normalization keeps raw reuse intact.
    let a_guid = rt1.nodes[&a_id].wire_guid.expect("a guid");
    if let Some(raw_a) = rt1
        .preserved
        .as_mut()
        .expect("preserved")
        .raw_node_changes
        .get_mut(&a_guid)
        && let Some(obj) = raw_a.as_object_mut()
    {
        obj.insert("exportSettings".to_owned(), serde_json::json!([]));
    }

    let fig2 = compiler
        .compile_fig(&rt1, &AssetStore::new(), None)
        .expect("compile moved & reordered");
    let (wire_ncs2, _) = decode_fig_message_parts(&fig2);
    let wire_a = wire_ncs2[&(a_guid.session_id, a_guid.local_id)]
        .last()
        .expect("wire A");
    assert!(
        wire_a.get("exportSettings").is_some(),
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
        vec![c_id.clone(), a_id.clone()],
        "rebuilt first sibling must keep captured wire position rather than sorting after untouched sibling via 000000"
    );
}

#[test]
fn unprojected_removed_and_internal_canvas_records_survive_without_resurrecting_deleted_nodes() {
    let compiler = KiwiFigCompiler::new();
    let schema = default_fig_schema();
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
fn editing_grid_parent_preserves_untouched_child_placement() {
    let compiler = KiwiFigCompiler::new();
    let schema = default_fig_schema();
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
    let (wire_ncs2, _) = decode_fig_message_parts(&fig2);
    let wire_grid = wire_ncs2[&(1, 10)].last().expect("wire GridParent");
    let col_entries = wire_grid["gridColumns"]["entries"]
        .as_array()
        .expect("gridColumns entries");
    assert_eq!(col_entries.len(), 4);
    assert_eq!(col_entries[0]["id"]["sessionID"].as_u64(), Some(77));
    assert_eq!(col_entries[0]["id"]["localID"].as_u64(), Some(101));
    assert_eq!(col_entries[2]["id"]["sessionID"].as_u64(), Some(77));
    assert_eq!(col_entries[2]["id"]["localID"].as_u64(), Some(103));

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
        }),
        "untouched child anchor must reconcile to parent's newly emitted track GUIDs"
    );
}

#[test]
fn editing_text_node_preserves_inline_style_override_image_paint() {
    let compiler = KiwiFigCompiler::new();
    let schema = default_fig_schema();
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
                KiwiValue::Bytes(wire_hash_bytes.clone()),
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

    // Move & resize the Text node so export rebuilds its NodeChange instead of reusing raw_node_changes.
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
fn memory_budget_node_changes_limit_and_forged_blob_index_rejected() {
    let compiler = KiwiFigCompiler::new();

    // 1. Live KiwiSchema reservation charges and releases RequestMemoryBudget.
    let schema_budget = RequestMemoryBudget::new(2 * 1024 * 1024);
    assert_eq!(schema_budget.current_bytes(), 0);
    let (_schema_live, schema_res) =
        decode_binary_schema_with_budget(KIWI_SCHEMA_BIN, &schema_budget)
            .expect("decode schema with budget");
    assert!(
        schema_budget.current_bytes() > 0,
        "live KiwiSchema reservation must keep bytes accounted in RequestMemoryBudget"
    );
    drop(schema_res);
    assert_eq!(schema_budget.current_bytes(), 0);

    // 2. Shared RequestMemoryBudget rejects container when schema + data exceed combined budget.
    let schema_chunk = vec![b'A'; 40_000];
    let data_chunk = vec![b'B'; 40_000];
    let container_bytes = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        &schema_chunk,
        &data_chunk,
    )
    .expect("encode container");
    let tight_budget = RequestMemoryBudget::new(60_000);
    assert!(matches!(
        decode_fig_container_with_budget(&container_bytes, &tight_budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));

    // 3. MAX_NODE_CHANGES enforced in decode_message_with_budget BEFORE allocation.
    let schema = default_fig_schema();
    let mut bw = ByteWriter::new();
    bw.write_var_uint(4); // Message.nodeChanges field id
    bw.write_var_uint((MAX_NODE_CHANGES as u32) + 1);
    let over_nc_payload = bw.into_vec();
    let budget = RequestMemoryBudget::default();
    assert!(matches!(
        decode_message_with_budget(schema, "Message", &over_nc_payload, &budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            ..
        })
    ));

    // 4. Forged huge blob index in PreservedFigData::blobs rejected cleanly before allocation.
    let mut forged_preserved = PreservedFigData::default();
    forged_preserved.blobs.insert(
        100_000_000,
        RawBlobRef {
            index: 100_000_000,
            sha256: sha256_hex(b"x"),
            bytes_b64: "eA==".to_owned(),
        },
    );
    let forged_doc = AkDesignDocument {
        name: "Forged Blob".to_owned(),
        version: 1,
        preserved: Some(forged_preserved.into()),
        ..Default::default()
    };
    assert!(matches!(
        compiler.compile_fig(&forged_doc, &AssetStore::new(), None),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            ..
        })
    ));

    // 5. Base kitchen_sink succeeds under tight budget B while adding oversized video pushes import & export over B.
    let probe_import = RequestMemoryBudget::default();
    let (base_doc, base_assets) = import_fig_with_budget(KITCHEN_SINK_FIG_BYTES, &probe_import)
        .expect("probe base kitchen_sink import");
    let tight_import_limit = probe_import.peak_bytes().saturating_add(64 * 1024);
    assert!(
        import_fig_with_budget(
            KITCHEN_SINK_FIG_BYTES,
            &RequestMemoryBudget::new(tight_import_limit),
        )
        .is_ok(),
        "base fixture without large video must succeed under tight_import_limit"
    );

    let probe_export = RequestMemoryBudget::default();
    let _ = compile_fig_with_budget(&base_doc, &base_assets, None, &probe_export)
        .expect("probe base kitchen_sink export");
    let tight_export_limit = probe_export.peak_bytes().saturating_add(64 * 1024);
    assert!(
        compile_fig_with_budget(
            &base_doc,
            &base_assets,
            None,
            &RequestMemoryBudget::new(tight_export_limit),
        )
        .is_ok(),
        "base fixture export without large video must succeed under tight_export_limit"
    );

    let orig_zip = read_zip_archive(KITCHEN_SINK_FIG_BYTES).expect("read kitchen_sink zip");
    let mut video_entries = BTreeMap::new();
    for (k, v) in &orig_zip {
        video_entries.insert(
            k.clone(),
            ZipWriteEntry {
                data: v.clone(),
                deflate: k == "canvas.fig" || k == "meta.json",
            },
        );
    }
    let oversized_video_len = probe_import
        .peak_bytes()
        .max(probe_export.peak_bytes())
        .saturating_add(128 * 1024);
    video_entries.insert(
        "videos/big_clip.mp4".to_owned(),
        ZipWriteEntry {
            data: vec![0x5a_u8; oversized_video_len],
            deflate: false,
        },
    );
    let video_fig = write_zip_archive(&video_entries).expect("write video fig");
    assert!(matches!(
        import_fig_with_budget(&video_fig, &RequestMemoryBudget::new(tight_import_limit)),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));

    let (video_doc, video_assets) = compiler
        .import_fig(&video_fig)
        .expect("import video fig under default budget");
    assert!(matches!(
        compile_fig_with_budget(
            &video_doc,
            &video_assets,
            None,
            &RequestMemoryBudget::new(tight_export_limit),
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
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

    let export_settings = serde_json::json!([
        {
            "suffix": "@2x",
            "imageType": "PNG",
            "constraint": {
                "type": "CONTENT_SCALE",
                "value": 2.0
            }
        }
    ]);
    let unmodeled = rt1
        .preserved
        .as_mut()
        .expect("preserved")
        .node_unmodeled_fields
        .entry(card_guid)
        .or_default();
    unmodeled.insert("exportSettings".to_owned(), export_settings);
    unmodeled.insert(
        "derivedTextData".to_owned(),
        serde_json::json!({ "layoutSize": { "x": 1.0, "y": 1.0 } }),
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
    let (wire_ncs, _) = decode_fig_message_parts(&fig2);
    let wire_card = wire_ncs[&(card_guid.session_id, card_guid.local_id)]
        .last()
        .expect("wire card");
    let wire_es = wire_card
        .get("exportSettings")
        .expect("exportSettings must survive layout invalidation");
    assert_eq!(wire_es[0]["suffix"], "@2x");
    assert_eq!(wire_es[0]["imageType"], "PNG");
    assert!(
        wire_card.get("derivedTextData").is_none(),
        "stale derivedTextData must be dropped on invalidation"
    );
    assert!((wire_card["size"]["x"].as_f64().expect("size x") - 220.0).abs() < 1e-3);

    let (rt2, _) = compiler.import_fig(&fig2).expect("import invalidated");
    assert!(
        rt2.preserved
            .as_ref()
            .and_then(|p| p.node_unmodeled_fields.get(&card_guid))
            .and_then(|m| m.get("exportSettings"))
            .is_some(),
        "exportSettings must remain preserved after round-trip of invalidated node"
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
    let (wire_ncs, _) = decode_fig_message_parts(&fig);
    let wire_frame = wire_ncs[&(frame_guid.session_id, frame_guid.local_id)]
        .last()
        .expect("wire frame");
    assert_eq!(
        wire_frame
            .get("stackCounterAlignContent")
            .and_then(serde_json::Value::as_str),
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
        let (wire_ncs, _) = decode_fig_message_parts(&fig2);
        let wire_rect = wire_ncs[&(rect_guid.session_id, rect_guid.local_id)]
            .last()
            .expect("wire rect");
        assert!(
            wire_rect.get("sharedPluginData").is_none(),
            "foreign shared_plugin_data_* pluginData must not be moved to sharedPluginData"
        );
        let wire_foreign: Vec<PluginDataRecord> = wire_rect["pluginData"]
            .as_array()
            .expect("wire pluginData")
            .iter()
            .filter(|item| item["pluginID"].as_str() != Some("akort.design"))
            .map(|item| PluginDataRecord {
                plugin_id: item["pluginID"].as_str().unwrap_or("").to_owned(),
                key: item["key"].as_str().unwrap_or("").to_owned(),
                value: item["value"].as_str().unwrap_or("").to_owned(),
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
    let (fb_wire, _) = decode_fig_message_parts(&fallback_fig);
    let fb_rect = fb_wire[&(rect_guid.session_id, rect_guid.local_id)]
        .last()
        .expect("fb rect");
    let fb_foreign: Vec<PluginDataRecord> = fb_rect["pluginData"]
        .as_array()
        .expect("fb pluginData")
        .iter()
        .filter(|item| item["pluginID"].as_str() != Some("akort.design"))
        .map(|item| PluginDataRecord {
            plugin_id: item["pluginID"].as_str().unwrap_or("").to_owned(),
            key: item["key"].as_str().unwrap_or("").to_owned(),
            value: item["value"].as_str().unwrap_or("").to_owned(),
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

#[test]
fn zstd_decoder_window_is_reserved_against_request_memory_budget() {
    let payload = b"small-zstd-payload";
    let window_bytes = 4 * 1024 * 1024_usize;
    let mut frame = vec![0x28_u8, 0xb5, 0x2f, 0xfd, 0x00, 12 << 3];
    let block_hdr = 1_u32 | ((payload.len() as u32) << 3);
    frame.extend_from_slice(&[
        block_hdr as u8,
        (block_hdr >> 8) as u8,
        (block_hdr >> 16) as u8,
    ]);
    frame.extend_from_slice(payload);

    let tight_budget = RequestMemoryBudget::new(2 * 1024 * 1024);
    assert!(matches!(
        decompress_zstd_with_budget(
            &frame,
            MAX_ZSTD_WINDOW_BYTES,
            MAX_KIWI_DECOMPRESSED_BYTES,
            &tight_budget,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(tight_budget.current_bytes(), 0);

    let ok_budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let decoded = decompress_zstd_with_budget(
        &frame,
        MAX_ZSTD_WINDOW_BYTES,
        MAX_KIWI_DECOMPRESSED_BYTES,
        &ok_budget,
    )
    .expect("zstd decompress under sufficient budget");
    assert_eq!(decoded, payload);
    assert!(
        ok_budget.peak_bytes() >= window_bytes,
        "peak_bytes ({}) must include Zstd decoder window ({})",
        ok_budget.peak_bytes(),
        window_bytes
    );
    assert_eq!(ok_budget.current_bytes(), 0);

    // Single-segment frame with 4 MiB FCS requires 4 MiB window + 4 MiB output (> 5 MiB budget).
    let mut single_seg_frame = vec![0x28_u8, 0xb5, 0x2f, 0xfd, (2 << 6) | (1 << 5)];
    single_seg_frame.extend_from_slice(&(window_bytes as u32).to_le_bytes());
    let combined_tight = RequestMemoryBudget::new(5 * 1024 * 1024);
    assert!(matches!(
        decompress_zstd_with_budget(
            &single_seg_frame,
            MAX_ZSTD_WINDOW_BYTES,
            MAX_KIWI_DECOMPRESSED_BYTES,
            &combined_tight,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(combined_tight.current_bytes(), 0);
}

#[test]
fn import_fig_with_budget_keeps_asset_reservation_alive_until_drop() {
    let budget = RequestMemoryBudget::default();
    let (doc, assets) = import_fig_with_budget(KITCHEN_SINK_FIG_BYTES, &budget)
        .expect("import kitchen_sink with budget");
    let total_asset_bytes: usize = assets.blobs.values().map(Vec::len).sum();
    assert!(
        total_asset_bytes > 0,
        "kitchen_sink fixture must contain embedded image assets"
    );
    assert!(
        budget.current_bytes() >= total_asset_bytes,
        "live AssetStore must keep resident media bytes ({}) reserved in budget (current: {})",
        total_asset_bytes,
        budget.current_bytes()
    );
    drop((doc, assets));
    assert_eq!(
        budget.current_bytes(),
        0,
        "dropping imported doc and assets must release reservation"
    );
}

#[test]
fn compile_fig_with_budget_rejects_archive_exceeding_max_fig_input_bytes() {
    let page_id = NodeId::new("page-1");
    let rect_id = NodeId::new("rect-1");
    let mut doc = AkDesignDocument {
        name: "Oversized Archive".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            root_children: vec![rect_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        rect_id.clone(),
        NodeRecord {
            id: rect_id,
            parent: Some(page_id),
            kind: NodeKind::Rectangle,
            name: "Rect".to_owned(),
            width: 100.0,
            height: 100.0,
            ..Default::default()
        },
    );

    // 3 individually valid 6 MiB blobs exceed MAX_FIG_INPUT_BYTES (16 MiB) while staying under 64 MiB request budget.
    let mut assets = AssetStore::new();
    let blob_len = 6 * 1024 * 1024_usize;
    for tag in [1_u8, 2_u8, 3_u8] {
        let blob = vec![tag; blob_len];
        let sha = sha256_hex(&blob);
        assets.insert(
            sha.clone(),
            blob,
            AssetSnapshot {
                sha256: sha,
                ext: "png".to_owned(),
                width: Some(1),
                height: Some(1),
                byte_len: blob_len,
            },
        );
    }
    let budget = RequestMemoryBudget::default();
    assert!(matches!(
        compile_fig_with_budget(&doc, &assets, None, &budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            ..
        })
    ));
    assert_eq!(budget.current_bytes(), 0);

    // Boundary case: stored blobs alone sit just under MAX_FIG_INPUT_BYTES, pushed over by compressed canvas.fig + meta.json.
    let mut boundary_assets = AssetStore::new();
    let half_len = (MAX_FIG_INPUT_BYTES - 4096) / 2;
    for tag in [4_u8, 5_u8] {
        let blob = vec![tag; half_len];
        let sha = sha256_hex(&blob);
        boundary_assets.insert(
            sha.clone(),
            blob,
            AssetSnapshot {
                sha256: sha,
                ext: "png".to_owned(),
                width: Some(1),
                height: Some(1),
                byte_len: half_len,
            },
        );
    }
    let boundary_budget = RequestMemoryBudget::default();
    assert!(matches!(
        compile_fig_with_budget(&doc, &boundary_assets, None, &boundary_budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            ..
        })
    ));
    assert_eq!(boundary_budget.current_bytes(), 0);
}
