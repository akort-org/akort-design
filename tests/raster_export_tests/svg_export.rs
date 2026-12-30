use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, CornerRadii, Effect, EffectKind, FontSpec,
    GradientStop, ImageScaleMode, NodeId, NodeKind, Paint, PaintKind, ResolvedView, RgbaImage,
    Stroke, StrokeAlign, StrokeWeights, TextData, TextRun, TextStyle, Transform2D, VectorData,
};
use akort_design::raster::{
    RequestMemoryBudget, export_svg, export_svg_with_assets, export_svg_with_budget,
};
use akort_design::text_icons::CosmicTextShaper;

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, build_comprehensive_card_doc, make_node, make_solid_png,
    pixel_at, render_svg_to_rgba, solid_paint,
};

#[test]
fn deterministic_svg_export_is_valid_xml_with_sorted_attrs() {
    let (doc, _assets) = build_comprehensive_card_doc();
    let resolved = ResolvedView::default();
    let shaper = MockTextShaper::new();
    let icons = MockIcons;

    let svg1 = export_svg(&doc, &NodeId::new("card"), &resolved, &shaper, &icons)
        .expect("first svg export");
    let svg2 = export_svg(&doc, &NodeId::new("card"), &resolved, &shaper, &icons)
        .expect("second svg export");

    assert_eq!(svg1, svg2);
    assert!(svg1.starts_with(
        r#"<svg height="194" viewBox="0 0 254 194" width="254" xmlns="http://www.w3.org/2000/svg">"#
    ));
    assert!(svg1.contains("<defs>"));
    assert!(svg1.contains("<linearGradient"));
    assert!(svg1.contains("<text "));
    assert!(svg1.contains("<tspan "));
    assert!(svg1.contains(r#"data-icon="check""#));

    roxmltree::Document::parse(&svg1).expect("exported SVG must be well-formed XML");
}

#[test]
fn svg_export_renders_images_angular_diamond_and_booleans() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("img-asset", make_solid_png(4, 4, [20, 160, 220, 255]));

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 240.0, 160.0);
    root.is_artboard = true;
    root.clips_content = true;

    let mut img_rect = make_node("img-rect", NodeKind::Rectangle, 8.0, 8.0, 32.0, 32.0);
    img_rect.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "img-asset".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    });

    let stops = vec![
        GradientStop {
            position: 0.0,
            color: ColorRgba::new(1.0, 0.2, 0.1, 1.0),
            token_ref: None,
        },
        GradientStop {
            position: 1.0,
            color: ColorRgba::new(0.1, 0.3, 1.0, 1.0),
            token_ref: None,
        },
    ];

    let mut angular = make_node("ang", NodeKind::Rectangle, 48.0, 8.0, 32.0, 32.0);
    angular.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientAngular {
            stops: stops.clone(),
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    });

    let mut diamond = make_node("dia", NodeKind::Rectangle, 88.0, 8.0, 32.0, 32.0);
    diamond.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientDiamond {
            stops,
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    });

    let mut add_bool = |id: &str, op: BooleanOp, x: f32, y: f32| -> NodeId {
        let mut bn = make_node(id, NodeKind::BooleanOperation, x, y, 40.0, 32.0);
        bn.boolean_op = Some(op);
        bn.fills.push(solid_paint(0.2, 0.5, 0.8, 1.0));
        let a_id = format!("{id}-a");
        let b_id = format!("{id}-b");
        let ca = make_node(&a_id, NodeKind::Rectangle, 0.0, 0.0, 28.0, 28.0);
        let cb = make_node(&b_id, NodeKind::Ellipse, 12.0, 4.0, 24.0, 24.0);
        bn.children = vec![ca.id.clone(), cb.id.clone()];
        let out_id = bn.id.clone();
        doc.nodes.insert(ca.id.clone(), ca);
        doc.nodes.insert(cb.id.clone(), cb);
        doc.nodes.insert(bn.id.clone(), bn);
        out_id
    };

    let b_sub = add_bool("b-sub", BooleanOp::Subtract, 8.0, 56.0);
    let b_int = add_bool("b-int", BooleanOp::Intersect, 56.0, 56.0);
    let b_exc = add_bool("b-exc", BooleanOp::Exclude, 104.0, 56.0);
    let b_uni = add_bool("b-uni", BooleanOp::Union, 152.0, 56.0);

    root.children = vec![
        img_rect.id.clone(),
        angular.id.clone(),
        diamond.id.clone(),
        b_sub,
        b_int,
        b_exc,
        b_uni,
    ];
    for n in [root, img_rect, angular, diamond] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let svg = export_svg_with_assets(
        &doc,
        &NodeId::new("root"),
        &resolved,
        &assets,
        &shaper,
        &icons,
    )
    .expect("export svg with assets");

    roxmltree::Document::parse(&svg).expect("valid XML");
    usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("valid usvg tree");

    assert!(svg.contains("<image "));
    assert!(svg.contains(r#"href="data:image/png;base64,"#));
    assert!(svg.contains(r#"data-gradient-kind="angular""#));
    assert!(svg.contains(r#"data-gradient-kind="diamond""#));
    assert!(!svg.contains("<radialGradient"));
    assert!(svg.contains(r#"data-boolean-op="subtract""#));
    assert!(svg.contains("<mask "));
    assert!(svg.contains(r##"fill="#ffffff""##));
    assert!(svg.contains(r##"fill="#000000""##));
    assert!(svg.contains(r#"data-boolean-op="intersect""#));
    assert!(svg.contains("<clipPath "));
    assert!(svg.contains(r#"data-boolean-op="exclude""#));
    assert!(svg.contains(r#"data-boolean-op="union""#));
}

#[test]
fn svg_boolean_ops_rendered_pixel_coverage_including_evenodd_and_nested() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_bool_svg = |op: BooleanOp| -> RgbaImage {
        let mut doc = AkDesignDocument::default();
        let mut bn = make_node("b", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
        bn.boolean_op = Some(op);
        bn.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
        let a = make_node("a", NodeKind::Rectangle, 0.0, 0.0, 20.0, 30.0);
        let b = make_node("c", NodeKind::Rectangle, 10.0, 0.0, 20.0, 30.0);
        bn.children = vec![a.id.clone(), b.id.clone()];
        doc.nodes.insert(a.id.clone(), a);
        doc.nodes.insert(b.id.clone(), b);
        doc.nodes.insert(bn.id.clone(), bn);
        let svg = export_svg(&doc, &NodeId::new("b"), &resolved, &shaper, &icons)
            .expect("export boolean svg");
        render_svg_to_rgba(&svg)
    };

    let union_img = render_bool_svg(BooleanOp::Union);
    assert_eq!(pixel_at(&union_img, 5, 15)[3], 255);
    assert_eq!(pixel_at(&union_img, 15, 15)[3], 255);
    assert_eq!(pixel_at(&union_img, 25, 15)[3], 255);

    let sub_img = render_bool_svg(BooleanOp::Subtract);
    assert_eq!(pixel_at(&sub_img, 5, 15)[3], 255);
    assert_eq!(pixel_at(&sub_img, 15, 15)[3], 0);
    assert_eq!(pixel_at(&sub_img, 25, 15)[3], 0);

    let int_img = render_bool_svg(BooleanOp::Intersect);
    assert_eq!(pixel_at(&int_img, 5, 15)[3], 0);
    assert_eq!(pixel_at(&int_img, 15, 15)[3], 255);
    assert_eq!(pixel_at(&int_img, 25, 15)[3], 0);

    let mut excl_doc = AkDesignDocument::default();
    let mut excl = make_node("excl", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
    excl.boolean_op = Some(BooleanOp::Exclude);
    excl.fills.push(solid_paint(0.0, 0.5, 1.0, 1.0));
    let mut ring = make_node("ring", NodeKind::Vector, 0.0, 0.0, 30.0, 30.0);
    ring.vector = Some(VectorData {
        winding_rule: Some("evenodd".to_owned()),
        path_commands: vec![
            "M 0 0 L 30 0 L 30 30 L 0 30 Z M 10 10 L 20 10 L 20 20 L 10 20 Z".to_owned(),
        ],
        ..VectorData::default()
    });
    let bar = make_node("bar", NodeKind::Rectangle, 12.0, 0.0, 6.0, 30.0);
    excl.children = vec![ring.id.clone(), bar.id.clone()];
    excl_doc.nodes.insert(ring.id.clone(), ring);
    excl_doc.nodes.insert(bar.id.clone(), bar);
    excl_doc.nodes.insert(excl.id.clone(), excl);

    let excl_svg = export_svg(&excl_doc, &NodeId::new("excl"), &resolved, &shaper, &icons)
        .expect("export exclude evenodd svg");
    let excl_img = render_svg_to_rgba(&excl_svg);
    assert_eq!(pixel_at(&excl_img, 5, 5)[3], 255);
    assert_eq!(pixel_at(&excl_img, 15, 5)[3], 0);
    assert_eq!(pixel_at(&excl_img, 15, 15)[3], 255);
    assert_eq!(pixel_at(&excl_img, 11, 15)[3], 0);

    let mut nested_doc = AkDesignDocument::default();
    let mut outer = make_node("outer", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
    outer.boolean_op = Some(BooleanOp::Subtract);
    outer.fills.push(solid_paint(0.2, 0.8, 0.3, 1.0));

    let mut inner = make_node("inner", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
    inner.boolean_op = Some(BooleanOp::Union);
    let na = make_node("na", NodeKind::Rectangle, 0.0, 0.0, 15.0, 30.0);
    let nb = make_node("nb", NodeKind::Rectangle, 15.0, 0.0, 15.0, 30.0);
    inner.children = vec![na.id.clone(), nb.id.clone()];

    let nc = make_node("nc", NodeKind::Rectangle, 10.0, 10.0, 10.0, 10.0);
    outer.children = vec![inner.id.clone(), nc.id.clone()];
    for n in [outer, inner, na, nb, nc] {
        nested_doc.nodes.insert(n.id.clone(), n);
    }
    let nested_svg = export_svg(
        &nested_doc,
        &NodeId::new("outer"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export nested boolean svg");
    let nested_img = render_svg_to_rgba(&nested_svg);
    assert_eq!(pixel_at(&nested_img, 5, 15)[3], 255);
    assert_eq!(pixel_at(&nested_img, 25, 15)[3], 255);
    assert_eq!(pixel_at(&nested_img, 15, 15)[3], 0);
}

#[test]
fn svg_nested_right_exclude_stays_linear_bounded() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let levels = 12usize;
    let leaf = make_node(
        &format!("r-{levels}"),
        NodeKind::Rectangle,
        24.0,
        0.0,
        16.0,
        40.0,
    );
    let mut prev_id = leaf.id.clone();
    doc.nodes.insert(leaf.id.clone(), leaf);

    for i in (0..levels).rev() {
        let rect = make_node(
            &format!("r-{i}"),
            NodeKind::Rectangle,
            (i as f32) * 2.0,
            0.0,
            12.0,
            40.0,
        );
        let mut excl = make_node(
            &format!("e-{i}"),
            NodeKind::BooleanOperation,
            0.0,
            0.0,
            40.0,
            40.0,
        );
        excl.boolean_op = Some(BooleanOp::Exclude);
        if i == 0 {
            excl.fills.push(solid_paint(0.1, 0.5, 0.9, 1.0));
        }
        excl.children = vec![rect.id.clone(), prev_id];
        prev_id = excl.id.clone();
        doc.nodes.insert(rect.id.clone(), rect);
        doc.nodes.insert(excl.id.clone(), excl);
    }

    let svg = export_svg(&doc, &NodeId::new("e-0"), &resolved, &shaper, &icons)
        .expect("export 12-level right-nested exclude svg");
    let mask_count = svg.matches("<mask ").count();
    assert!(
        mask_count < 100,
        "expected linear mask count, got {mask_count}"
    );
    roxmltree::Document::parse(&svg).expect("valid XML");
    let rendered = render_svg_to_rgba(&svg);
    assert_eq!(rendered.width, 40);
    assert_eq!(rendered.height, 40);
    assert_eq!(pixel_at(&rendered, 0, 20)[3], 255);
    assert_eq!(pixel_at(&rendered, 2, 20)[3], 0);
    assert_eq!(pixel_at(&rendered, 4, 20)[3], 255);
    assert_eq!(pixel_at(&rendered, 38, 20)[3], 255);
}

#[test]
fn f60_svg_export_parity_and_explicit_capability_diagnostics() {
    let cosmic = CosmicTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("crop-img", make_solid_png(16, 16, [40, 200, 100, 255]));

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 200.0, 200.0);
    root.is_artboard = true;
    root.clips_content = true;

    let mut rad = make_node("rad-noncentral", NodeKind::Rectangle, 0.0, 0.0, 40.0, 40.0);
    rad.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientRadial {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
                    token_ref: None,
                },
            ],
            transform: Transform2D {
                m00: 1.0,
                m01: 0.0,
                m02: 0.25,
                m10: 0.0,
                m11: 0.5,
                m12: 0.1,
            },
            interpolation: Default::default(),
        },
    });

    let mut crop = make_node("img-crop", NodeKind::Rectangle, 45.0, 0.0, 40.0, 40.0);
    crop.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "crop-img".to_owned(),
            scale_mode: ImageScaleMode::Crop,
            image_transform: Some(Transform2D {
                m00: 0.5,
                m01: 0.0,
                m02: 0.25,
                m10: 0.0,
                m11: 0.5,
                m12: 0.25,
            }),
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    });

    let mut asym = make_node("asym-stroke", NodeKind::Rectangle, 90.0, 0.0, 40.0, 40.0);
    asym.corner_radii = CornerRadii::uniform(8.0);
    asym.stroke_weights = Some(StrokeWeights {
        top: 6.0,
        right: 2.0,
        bottom: 6.0,
        left: 2.0,
    });
    asym.strokes.push(Stroke {
        paint: solid_paint(0.1, 0.2, 0.3, 1.0),
        weight: 4.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    });

    let mut stroke_in = make_node("stroke-in", NodeKind::Rectangle, 0.0, 50.0, 30.0, 30.0);
    stroke_in.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    });

    let mut stroke_out = make_node("stroke-out", NodeKind::Rectangle, 45.0, 50.0, 30.0, 30.0);
    stroke_out.strokes.push(Stroke {
        paint: solid_paint(0.0, 1.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });

    let mut txt_alpha = make_node("txt-alpha", NodeKind::Text, 0.0, 100.0, 120.0, 30.0);
    txt_alpha.text = Some(TextData {
        content: "HiThere".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 16.0,
            color: Some(ColorRgba::new(0.0, 0.0, 0.0, 0.5)),
            ..TextStyle::default()
        },
        runs: vec![TextRun {
            start: 0,
            end: 2,
            style: TextStyle {
                font_size: 16.0,
                color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
                ..TextStyle::default()
            },
        }],
        ..TextData::default()
    });

    let mut txt_zero = make_node("txt-zero", NodeKind::Text, 0.0, 140.0, 120.0, 30.0);
    txt_zero.text = Some(TextData {
        content: "HIDDEN_MAX_LINES_ZERO".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 14.0,
            color: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        max_lines: Some(0),
        ..TextData::default()
    });

    let mut diag_node = make_node("diag-node", NodeKind::Rectangle, 140.0, 50.0, 40.0, 40.0);
    diag_node.blend_mode = BlendMode::LinearBurn;
    diag_node.fills.push(solid_paint(0.5, 0.5, 0.5, 1.0));
    diag_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius: 4.0 },
        color_token: None,
    });

    root.children = vec![
        rad.id.clone(),
        crop.id.clone(),
        asym.id.clone(),
        stroke_in.id.clone(),
        stroke_out.id.clone(),
        txt_alpha.id.clone(),
        txt_zero.id.clone(),
        diag_node.id.clone(),
    ];
    for n in [
        root, rad, crop, asym, stroke_in, stroke_out, txt_alpha, txt_zero, diag_node,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let budget = RequestMemoryBudget::default();
    let out = export_svg_with_budget(
        &doc,
        &NodeId::new("root"),
        &resolved,
        &assets,
        &cosmic,
        &icons,
        &budget,
    )
    .expect("export parity SVG");

    let parsed = roxmltree::Document::parse(&out.svg).expect("valid SVG XML");
    assert!(parsed.descendants().any(|n| {
        n.has_tag_name("radialGradient") && n.attribute("gradientTransform").is_some()
    }));
    assert!(parsed.descendants().any(|n| {
        n.has_tag_name("g")
            && n.attribute("clip-path").is_some()
            && n.descendants()
                .any(|c| c.has_tag_name("use") && c.attribute("transform").is_some())
    }));
    assert!(
        parsed
            .descendants()
            .any(|n| n.has_tag_name("path") && n.attribute("fill") == Some("#1a334d"))
    );
    assert!(parsed.descendants().any(|n| {
        n.has_tag_name("rect")
            && n.attribute("stroke") == Some("#ff0000")
            && n.attribute("clip-path").is_some()
    }));
    assert!(parsed.descendants().any(|n| {
        n.has_tag_name("rect")
            && n.attribute("stroke") == Some("#00ff00")
            && n.attribute("mask").is_some()
    }));
    assert!(parsed.descendants().any(|n| {
        n.has_tag_name("tspan")
            && n.attribute("fill") == Some("#ff0000")
            && n.attribute("fill-opacity") == Some("1")
    }));
    assert!(!out.svg.contains("HIDDEN_MAX_LINES_ZERO"));
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "SvgUnsupportedBackgroundBlur")
    );
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "SvgBlendModeApproximation")
    );
}

#[test]
fn a_boolean_mask_with_fewer_pixels_than_its_size_is_reported() {
    // One mask is too long, one has too many pixels, and one fits.
    for (size, reported) in [
        ([20_000.0, 4.0], true),
        ([6_000.0, 6_000.0], true),
        ([400.0, 400.0], false),
    ] {
        let [w, h]: [f32; 2] = size;
        let mut union = make_node("union", NodeKind::BooleanOperation, 0.0, 0.0, w, h);
        union.boolean_op = Some(BooleanOp::Union);
        union.fills.push(solid_paint(0.2, 0.5, 0.8, 1.0));
        let mut doc = AkDesignDocument::default();
        // More operands than the export keeps as nested masks.
        for i in 0..20 {
            let bar = make_node(&format!("bar{i}"), NodeKind::Rectangle, 0.0, 0.0, w, h);
            union.children.push(bar.id.clone());
            doc.nodes.insert(bar.id.clone(), bar);
        }
        doc.nodes.insert(union.id.clone(), union);
        let svg = export_svg_with_budget(
            &doc,
            &NodeId::new("union"),
            &ResolvedView::default(),
            &MockAssets::new(),
            &MockTextShaper::new(),
            &MockIcons,
            &RequestMemoryBudget::default(),
        )
        .unwrap();
        let shrunk = svg
            .diagnostics
            .iter()
            .filter(|d| d.code == "BooleanMaskDownscaled" && d.node_id.as_deref() == Some("union"));
        assert_eq!(shrunk.count(), usize::from(reported), "{size:?}");
    }
}
