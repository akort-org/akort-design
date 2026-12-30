use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, Align, AssetSnapshot, AssetStore, BlendMode, BooleanOp, ColorRgba,
    ComponentPropDef, ComponentPropType, DocumentColorProfile, Effect, EffectKind, FontSpec,
    ImageFilters, ImageScaleMode, InstanceOverride, LetterSpacing, LineHeight, LineList, ListStyle,
    NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind, PropertyValue, SizingMode,
    SourceId, TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration,
    TextRun, TextStyle, Transform2D, UnknownEffectRaw, UnknownPaintRaw, VariableValue,
};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, decode_binary_schema, decode_fig_container, decode_message,
    encode_message, read_zip_archive, try_default_fig_schema, utf8_offset_to_utf16,
    utf16_offset_to_utf8,
};
use akort_design::traits::FigCompiler;

use crate::common::{KITCHEN_SINK_FIG_BYTES, build_comprehensive_doc_base, sha256_hex};
use crate::variables_styles::add_comprehensive_doc_variables_and_styles;

fn add_comprehensive_doc_extra_nodes(doc: &mut AkDesignDocument, assets: &mut AssetStore) {
    let board_id = NodeId::new("board.root");
    let bool_id = NodeId::new("board.boolean");
    let text_id = NodeId::new("board.rich-text");
    let comp_set_id = NodeId::new("comp.button-set");
    let comp_id = NodeId::new("comp.button");
    let comp_label_id = NodeId::new("comp.button-label");
    let inst_id = NodeId::new("board.button-inst");
    let icon_id = NodeId::new("board.icon");
    let image_id = NodeId::new("board.image");

    let img_hash = "ed0fb1b1f907145c943d9b21f96ce826e358d977";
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

    doc.nodes.insert(
        bool_id.clone(),
        NodeRecord {
            id: bool_id,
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
            id: text_id,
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
                    opentype_features: BTreeMap::from([("liga".to_owned(), 1)]),
                    ..TextStyle::default()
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
                        ..TextStyle::default()
                    },
                }],
                align: TextAlign::Center,
                align_vertical: TextAlignVertical::Center,
                auto_resize: TextAutoResize::Height,
                paragraph_spacing: 8.0,
                paragraph_indent: 4.0,
                hanging_punctuation: true,
                list: vec![LineList::new(ListStyle::Unordered)],
                max_lines: Some(3),
                no_fill: false,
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
            parent: Some(comp_set_id),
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
                    default_value: PropertyValue::Bool(false),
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
            id: inst_id,
            source_id: Some(SourceId::new("board.button-inst").expect("sid")),
            parent: Some(board_id.clone()),
            kind: NodeKind::Instance,
            name: "SubmitButton".to_owned(),
            width: 120.0,
            height: 40.0,
            component_id: Some(comp_id),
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
            id: icon_id,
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
            id: image_id,
            source_id: Some(SourceId::new("board.image").expect("sid")),
            parent: Some(board_id),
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
                    rotation: 0.0,
                },
            }],
            ..Default::default()
        },
    );
}

fn build_comprehensive_document() -> (AkDesignDocument, AssetStore) {
    let (mut doc, mut assets) = build_comprehensive_doc_base();
    add_comprehensive_doc_variables_and_styles(&mut doc);
    add_comprehensive_doc_extra_nodes(&mut doc, &mut assets);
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
    assert!(zip.contains_key("images/ed0fb1b1f907145c943d9b21f96ce826e358d977"));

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
                .get("ed0fb1b1f907145c943d9b21f96ce826e358d977"))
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
    assert_eq!(rt_td.list, [LineList::new(ListStyle::Unordered)]);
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

    // Edit image-fill-png so export synthesizes its NodeChange (not verbatim wire_store).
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

fn single_rect_doc(fills: Vec<Paint>, effects: Vec<Effect>) -> AkDesignDocument {
    let mut doc = AkDesignDocument::default();
    let page_id = NodeId::new("page.1");
    let rect_id = NodeId::new("rect.1");
    doc.pages.push(akort_design::ir::PageMeta {
        id: page_id.clone(),
        name: "Page 1".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![rect_id.clone()],
    });
    doc.nodes.insert(
        page_id.clone(),
        NodeRecord {
            id: page_id.clone(),
            kind: NodeKind::Canvas,
            name: "Page 1".to_owned(),
            children: vec![rect_id.clone()],
            ..Default::default()
        },
    );
    doc.nodes.insert(
        rect_id.clone(),
        NodeRecord {
            id: rect_id,
            parent: Some(page_id),
            kind: NodeKind::Rectangle,
            name: "ExoticRect".to_owned(),
            width: 100.0,
            height: 100.0,
            fills,
            effects,
            ..Default::default()
        },
    );
    doc
}

#[test]
fn unknown_paint_and_effect_discriminants_preserve_wire_value() {
    let compiler = KiwiFigCompiler::new();
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let paint_bytes = encode_message(
        schema,
        "Paint",
        &KiwiValue::Object(BTreeMap::from([
            (
                "type".to_owned(),
                KiwiValue::Enum("UNKNOWN_987".into(), 987),
            ),
            ("opacity".to_owned(), KiwiValue::Float(0.75)),
            ("visible".to_owned(), KiwiValue::Bool(true)),
            ("blendMode".to_owned(), KiwiValue::enum_named("NORMAL")),
        ])),
    )
    .expect("encode unknown paint");
    let effect_bytes = encode_message(
        schema,
        "Effect",
        &KiwiValue::Object(BTreeMap::from([
            (
                "type".to_owned(),
                KiwiValue::Enum("UNKNOWN_987".into(), 987),
            ),
            ("visible".to_owned(), KiwiValue::Bool(true)),
            ("blendMode".to_owned(), KiwiValue::enum_named("NORMAL")),
            ("radius".to_owned(), KiwiValue::Float(5.0)),
        ])),
    )
    .expect("encode unknown effect");

    let cases = [
        (
            UnknownPaintRaw::from_kiwi_bytes(paint_bytes),
            UnknownEffectRaw::from_kiwi_bytes(effect_bytes),
        ),
        (UnknownPaintRaw::default(), UnknownEffectRaw::default()),
    ];
    for (paint_raw, effect_raw) in cases {
        let doc = single_rect_doc(
            vec![Paint {
                visible: true,
                opacity: 0.75,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Custom {
                    kind: "UNKNOWN_987".to_owned(),
                    raw: paint_raw,
                },
            }],
            vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::Exotic {
                    kind: "UNKNOWN_987".to_owned(),
                    raw: effect_raw,
                },
                color_token: None,
            }],
        );
        let fig = compiler
            .compile_fig(&doc, &AssetStore::new(), None)
            .expect("compile unknown discriminant");
        let zip = read_zip_archive(&fig).expect("read zip");
        let container = decode_fig_container(&zip["canvas.fig"]).expect("decode container");
        let wire_schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
        let msg = decode_message(&wire_schema, "Message", &container.data_raw).expect("decode msg");
        let nc = msg
            .field("nodeChanges")
            .and_then(KiwiValue::as_array)
            .expect("nodeChanges")
            .iter()
            .find(|n| n.field("name").and_then(KiwiValue::as_str) == Some("ExoticRect"))
            .expect("ExoticRect");
        let paint_type = nc
            .field("fillPaints")
            .and_then(KiwiValue::as_array)
            .and_then(|a| a.first())
            .and_then(|p| p.field("type"));
        assert_eq!(
            paint_type,
            Some(&KiwiValue::Enum("UNKNOWN_987".to_owned(), 987))
        );
        let effect_type = nc
            .field("effects")
            .and_then(KiwiValue::as_array)
            .and_then(|a| a.first())
            .and_then(|e| e.field("type"));
        assert_eq!(
            effect_type,
            Some(&KiwiValue::Enum("UNKNOWN_987".to_owned(), 987))
        );

        let (rt_doc, _) = compiler.import_fig(&fig).expect("reimport unknown");
        let rt_node = rt_doc
            .nodes
            .values()
            .find(|n| n.name == "ExoticRect")
            .expect("ExoticRect in reimported doc");
        assert!(matches!(
            &rt_node.fills[0].kind,
            PaintKind::Custom { kind, .. } if kind == "UNKNOWN_987"
        ));
        assert!(matches!(
            &rt_node.effects[0].kind,
            EffectKind::Exotic { kind, .. } if kind == "UNKNOWN_987"
        ));
    }
}

#[test]
fn corrupt_unknown_paint_and_effect_kiwi_bytes_fail_compilation() {
    let compiler = KiwiFigCompiler::new();
    let corrupt = vec![0xFF, 0xFF];
    let cases = [
        single_rect_doc(
            vec![Paint {
                kind: PaintKind::Pattern {
                    raw: UnknownPaintRaw::from_kiwi_bytes(corrupt.clone()),
                },
                ..Paint::default()
            }],
            Vec::new(),
        ),
        single_rect_doc(
            vec![Paint {
                kind: PaintKind::Custom {
                    kind: "UNKNOWN_987".to_owned(),
                    raw: UnknownPaintRaw::from_kiwi_bytes(corrupt.clone()),
                },
                ..Paint::default()
            }],
            Vec::new(),
        ),
        single_rect_doc(
            Vec::new(),
            vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::Exotic {
                    kind: "UNKNOWN_987".to_owned(),
                    raw: UnknownEffectRaw::from_kiwi_bytes(corrupt),
                },
                color_token: None,
            }],
        ),
    ];
    for doc in cases {
        let err = compiler
            .compile_fig(&doc, &AssetStore::new(), None)
            .expect_err("corrupt kiwi_bytes without metadata must fail");
        assert!(
            matches!(err, DesignError::Codec(_)),
            "expected DesignError::Codec, got {err:?}"
        );
    }

    // Corrupt kiwi_bytes with Null metadata must still fail closed.
    let doc_null_meta = single_rect_doc(
        vec![Paint {
            kind: PaintKind::Pattern {
                raw: UnknownPaintRaw {
                    kiwi_bytes: vec![0xFF, 0xFF],
                    metadata: Some(PropertyValue::Null),
                },
            },
            ..Paint::default()
        }],
        Vec::new(),
    );
    assert!(matches!(
        compiler.compile_fig(&doc_null_meta, &AssetStore::new(), None),
        Err(DesignError::Codec(_))
    ));

    // Non-object legacy metadata (e.g. numeric literal) must fail compilation with Codec error.
    let bad = PropertyValue::Int(42);
    let non_object_cases = [
        single_rect_doc(
            vec![Paint {
                kind: PaintKind::Pattern {
                    raw: UnknownPaintRaw::from_metadata(bad.clone()),
                },
                ..Paint::default()
            }],
            Vec::new(),
        ),
        single_rect_doc(
            vec![Paint {
                kind: PaintKind::Custom {
                    kind: "UNKNOWN_987".to_owned(),
                    raw: UnknownPaintRaw::from_metadata(bad.clone()),
                },
                ..Paint::default()
            }],
            Vec::new(),
        ),
        single_rect_doc(
            Vec::new(),
            vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::Exotic {
                    kind: "GLASS".to_owned(),
                    raw: UnknownEffectRaw::from_metadata(bad),
                },
                color_token: None,
            }],
        ),
    ];
    for doc in non_object_cases {
        assert!(matches!(
            compiler.compile_fig(&doc, &AssetStore::new(), None),
            Err(DesignError::Codec(_))
        ));
    }
}

#[test]
fn legacy_null_payload_and_authored_kind_precedence_roundtrip() {
    let compiler = KiwiFigCompiler::new();
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");

    // F129: legacy null metadata (as emitted by formatter for empty raw payloads) compiles cleanly.
    let null_doc = single_rect_doc(
        vec![
            Paint {
                kind: PaintKind::Pattern {
                    raw: UnknownPaintRaw::from_metadata(PropertyValue::Null),
                },
                ..Paint::default()
            },
            Paint {
                kind: PaintKind::Custom {
                    kind: "UNKNOWN_987".to_owned(),
                    raw: UnknownPaintRaw::from_metadata(PropertyValue::Null),
                },
                ..Paint::default()
            },
        ],
        vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::Exotic {
                kind: "GLASS".to_owned(),
                raw: UnknownEffectRaw::from_metadata(PropertyValue::Null),
            },
            color_token: None,
        }],
    );
    let fig = compiler
        .compile_fig(&null_doc, &AssetStore::new(), None)
        .expect("legacy null payloads must compile");
    let (rt_null, _) = compiler.import_fig(&fig).expect("reimport null payloads");
    let rt_node = rt_null
        .nodes
        .values()
        .find(|n| n.name == "ExoticRect")
        .expect("ExoticRect");
    assert!(matches!(rt_node.fills[0].kind, PaintKind::Pattern { .. }));
    assert!(matches!(
        &rt_node.fills[1].kind,
        PaintKind::Custom { kind, .. } if kind == "UNKNOWN_987"
    ));
    assert!(matches!(
        &rt_node.effects[0].kind,
        EffectKind::Exotic { kind, .. } if kind == "GLASS"
    ));

    // F130: authored kind always wins over stale `type` inside legacy metadata or kiwi_bytes.
    let noise_kiwi = encode_message(
        schema,
        "Effect",
        &KiwiValue::Object(BTreeMap::from([
            ("type".to_owned(), KiwiValue::enum_named("NOISE")),
            ("visible".to_owned(), KiwiValue::Bool(true)),
            ("radius".to_owned(), KiwiValue::Float(4.0)),
        ])),
    )
    .expect("encode noise effect");
    let noise_meta = PropertyValue::Object(BTreeMap::from([
        ("type".to_owned(), PropertyValue::String("NOISE".to_owned())),
        ("radius".to_owned(), PropertyValue::Float(4.0)),
    ]));
    for raw in [
        UnknownEffectRaw::from_metadata(noise_meta),
        UnknownEffectRaw::from_kiwi_bytes(noise_kiwi),
    ] {
        let doc = single_rect_doc(
            Vec::new(),
            vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::Exotic {
                    kind: "GLASS".to_owned(),
                    raw,
                },
                color_token: None,
            }],
        );
        let fig = compiler
            .compile_fig(&doc, &AssetStore::new(), None)
            .expect("compile authored GLASS over stale NOISE");
        let (rt, _) = compiler.import_fig(&fig).expect("reimport GLASS");
        let node = rt
            .nodes
            .values()
            .find(|n| n.name == "ExoticRect")
            .expect("ExoticRect");
        assert!(matches!(
            &node.effects[0].kind,
            EffectKind::Exotic { kind, .. } if kind == "GLASS"
        ));
    }
}
