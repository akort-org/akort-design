use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use akort_design::ir::{
    AkDesignDocument, Align, AssetStore, AutoLayout, BlendMode, ColorRgba, ConstraintAxis,
    Constraints, CornerRadii, DocumentColorProfile, Effect, EffectKind, EllipseArc, GradientStop,
    Justify, LayoutMode, MaskKind, NodeId, NodeKind, NodeRecord, Padding, PageMeta, Paint,
    PaintKind, SizingMode, SourceId, Stroke, StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights,
    Transform2D, VariableBindings, VectorData,
};
use akort_design::kiwi::{
    KiwiDef, KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, decode_binary_schema,
    decode_fig_container, decode_message, encode_binary_schema, kiwi_to_property, read_zip_archive,
    try_default_fig_schema,
};
use akort_design::layout::{build_local_transform2d, transform_point_2d};

pub(crate) const KITCHEN_SINK_FIG_BYTES: &[u8] = include_bytes!("../fixtures/kitchen_sink.fig");

pub(crate) type DecodedFigParts = (BTreeMap<(u32, u32), Vec<serde_json::Value>>, Vec<Vec<u8>>);

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn decode_fig_message_parts(fig_bytes: &[u8]) -> DecodedFigParts {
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
        let json = serde_json::to_value(kiwi_to_property(nc)).expect("kiwi_to_property to json");
        by_guid.entry(key).or_default().push(json);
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

pub(crate) fn schema_with_shared_plugin_data() -> (KiwiSchema, Vec<u8>) {
    let mut ext_schema = try_default_fig_schema()
        .expect("embedded fig.kiwi.bin schema")
        .clone();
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

pub(crate) fn extract_wire_transform(nc: &serde_json::Value) -> Transform2D {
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

pub(crate) fn assert_corners_match_wire_and_layout(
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

pub(crate) fn build_comprehensive_doc_base() -> (AkDesignDocument, AssetStore) {
    let mut doc = AkDesignDocument {
        name: "Comprehensive Suite".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::DisplayP3,
        ..Default::default()
    };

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
    let inst_id = NodeId::new("board.button-inst");
    let icon_id = NodeId::new("board.icon");
    let image_id = NodeId::new("board.image");

    let assets = AssetStore::new();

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
        bool_id,
        text_id,
        comp_set_id,
        inst_id,
        icon_id,
        image_id,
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
        background_token: None,
        root_children: vec![section_id.clone()],
    });

    doc.nodes.insert(
        section_id.clone(),
        NodeRecord {
            id: section_id.clone(),
            source_id: Some(SourceId::new("section.main").expect("sid")),
            parent: Some(page_id),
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
            parent: Some(section_id),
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
            id: stretch_child_id,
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
            id: group_id,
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
            id: rect_id,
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
                        interpolation: Default::default(),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.8,
                    blend_mode: BlendMode::Screen,
                    kind: PaintKind::GradientRadial {
                        stops: stops.clone(),
                        transform: Transform2D::identity(),
                        interpolation: Default::default(),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.7,
                    blend_mode: BlendMode::Overlay,
                    kind: PaintKind::GradientAngular {
                        stops: stops.clone(),
                        transform: Transform2D::identity(),
                        interpolation: Default::default(),
                    },
                },
                Paint {
                    visible: true,
                    opacity: 0.6,
                    blend_mode: BlendMode::Darken,
                    kind: PaintKind::GradientDiamond {
                        stops,
                        transform: Transform2D::identity(),
                        interpolation: Default::default(),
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
                    color_token: None,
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
                    color_token: None,
                },
                Effect {
                    visible: true,
                    blend_mode: BlendMode::Normal,
                    kind: EffectKind::LayerBlur { radius: 4.0 },
                    color_token: None,
                },
                Effect {
                    visible: true,
                    blend_mode: BlendMode::Normal,
                    kind: EffectKind::BackgroundBlur { radius: 16.0 },
                    color_token: None,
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
            id: rrect_id,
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
            id: ellipse_id,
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
            id: line_id,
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
            id: poly_id,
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
            id: star_id,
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
            id: vector_id,
            source_id: Some(SourceId::new("board.vector").expect("sid")),
            parent: Some(board_id),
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

    (doc, assets)
}
