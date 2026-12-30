use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, Effect, EffectKind, NodeId, NodeKind,
    OccurrenceId, PageMeta, ResolvedView, RgbaImage, Stroke, StrokeAlign, StrokeJoin, Transform2D,
    VectorData,
};
use akort_design::raster::{RasterOptions, Rasterizer, export_svg};
use akort_design::scene::expand_scene;

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, pixel_at, render_svg_to_rgba, solid_paint,
};

#[test]
fn standalone_nested_occurrence_honors_stored_world_transform_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let mut doc = AkDesignDocument::default();
    let mut parent = make_node("parent", NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
    let mut child = make_node("child", NodeKind::Rectangle, 10.0, 20.0, 40.0, 20.0);
    child.parent = Some(parent.id.clone());
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    parent.children = vec![child.id.clone()];
    doc.nodes.insert(parent.id.clone(), parent);
    doc.nodes.insert(child.id.clone(), child);

    let mut resolved = ResolvedView::default();
    resolved.world_transforms.insert(
        OccurrenceId::new("parent/child"),
        Transform2D {
            m00: 0.0,
            m01: -2.0,
            m02: 200.0,
            m10: 2.0,
            m11: 0.0,
            m12: 50.0,
        },
    );

    let raster = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("child"), &RasterOptions::default())
        .expect("render nested standalone child with scaled/rotated world transform");
    assert_eq!(raster.image.width, 40);
    assert_eq!(raster.image.height, 80);
    assert_eq!(pixel_at(&raster.image, 20, 40), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&raster.image, 10, 70), [255, 0, 0, 255]);

    let svg = export_svg(&doc, &NodeId::new("child"), &resolved, &shaper, &icons)
        .expect("export nested standalone child svg");
    let svg_img = render_svg_to_rgba(&svg);
    assert_eq!(svg_img.width, 40);
    assert_eq!(svg_img.height, 80);
    assert_eq!(pixel_at(&svg_img, 20, 40), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&svg_img, 10, 70), [255, 0, 0, 255]);

    let mut page_doc = AkDesignDocument::default();
    let mut box_node = make_node("box", NodeKind::Rectangle, 0.0, 0.0, 20.0, 10.0);
    box_node.fills.push(solid_paint(0.0, 1.0, 0.0, 1.0));
    page_doc.nodes.insert(box_node.id.clone(), box_node);
    page_doc.pages.push(PageMeta {
        id: NodeId::new("page-wt"),
        name: "WT".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("box")],
    });
    let mut page_resolved = ResolvedView::default();
    page_resolved.world_transforms.insert(
        OccurrenceId::new("box"),
        Transform2D {
            m00: 0.0,
            m01: -2.0,
            m02: 100.0,
            m10: 2.0,
            m11: 0.0,
            m12: 30.0,
        },
    );
    let page_raster = Rasterizer::new(&page_doc, &page_resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("page-wt"), &RasterOptions::default())
        .expect("render page with stored root world transform");
    let page_svg_img = render_svg_to_rgba(
        &export_svg(
            &page_doc,
            &NodeId::new("page-wt"),
            &page_resolved,
            &shaper,
            &icons,
        )
        .expect("export page svg with stored root world transform"),
    );
    assert_eq!(page_raster.image.width, 20);
    assert_eq!(page_raster.image.height, 40);
    assert_eq!(pixel_at(&page_raster.image, 10, 20), [0, 255, 0, 255]);
    assert_eq!(page_svg_img.width, 20);
    assert_eq!(page_svg_img.height, 40);
    assert_eq!(pixel_at(&page_svg_img, 10, 20), [0, 255, 0, 255]);
}

#[test]
fn f59_boolean_operation_without_fill_renders_stroke_and_shadows_in_png_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut artboard = make_node("bool-artboard", NodeKind::Frame, 0.0, 0.0, 80.0, 80.0);
    artboard.is_artboard = true;
    artboard.clips_content = true;

    let mut bool_node = make_node(
        "bool-union",
        NodeKind::BooleanOperation,
        0.0,
        0.0,
        64.0,
        64.0,
    );
    bool_node.parent = Some(artboard.id.clone());
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            offset_x: 0.0,
            offset_y: 12.0,
            radius: 2.0,
            spread: 0.0,
            show_shadow_behind_node: true,
        },
        color_token: None,
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
            offset_x: 4.0,
            offset_y: 4.0,
            radius: 1.0,
            spread: 0.0,
        },
        color_token: None,
    });

    let mut rect_a = make_node("bool-a", NodeKind::Rectangle, 12.0, 12.0, 24.0, 24.0);
    rect_a.parent = Some(bool_node.id.clone());
    let mut rect_b = make_node("bool-b", NodeKind::Rectangle, 24.0, 12.0, 24.0, 24.0);
    rect_b.parent = Some(bool_node.id.clone());
    bool_node.children = vec![rect_a.id.clone(), rect_b.id.clone()];
    artboard.children = vec![bool_node.id.clone()];

    for node in [artboard, bool_node, rect_a, rect_b] {
        doc.nodes.insert(node.id.clone(), node);
    }

    let assert_boolean_regions = |img: &RgbaImage, backend: &str| {
        let mut red_stroke = 0usize;
        let mut outer_stroke_green = 0usize;
        for y in 8..12 {
            for x in 14..46 {
                let px = pixel_at(img, x, y);
                if px[0] > 180 && px[1] < 50 && px[2] < 50 && px[3] > 150 {
                    red_stroke += 1;
                }
                if px[3] > 0 && (px[1] >= 50 || px[1] > px[0]) {
                    outer_stroke_green += 1;
                }
            }
        }
        assert!(
            red_stroke > 20,
            "{backend}: expected red outside stroke along top boundary of union, got {red_stroke}"
        );
        assert_eq!(
            outer_stroke_green, 0,
            "{backend}: outer stroke pixels along top boundary must be red, not green"
        );

        let center = pixel_at(img, 30, 24);
        assert!(
            center[0] < 50,
            "{backend}: interior center of fill-less union must not be filled red: {center:?}"
        );

        let mut green_inner = 0usize;
        for y in 12..18 {
            for x in 12..18 {
                let px = pixel_at(img, x, y);
                if px[1] > px[0] && px[1] > px[2] && px[3] > 0 {
                    green_inner += 1;
                }
            }
        }
        assert!(
            green_inner > 10,
            "{backend}: expected green inner-shadow pixels near top-left interior edge, got {green_inner}"
        );

        let mut blue_drop = 0usize;
        for y in 42..50 {
            for x in 16..44 {
                let px = pixel_at(img, x, y);
                if px[2] > px[0] && px[2] > px[1] && px[3] > 0 {
                    blue_drop += 1;
                }
            }
        }
        assert!(
            blue_drop > 20,
            "{backend}: expected blue drop-shadow pixels below union, got {blue_drop}"
        );
    };

    let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("bool-artboard"), &RasterOptions::default())
        .expect("render fill-less boolean operation png");
    assert_boolean_regions(&png.image, "PNG");

    let svg = export_svg(
        &doc,
        &NodeId::new("bool-artboard"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export fill-less boolean operation svg");
    roxmltree::Document::parse(&svg).expect("exported boolean SVG must be valid XML");
    let svg_img = render_svg_to_rgba(&svg);
    assert_boolean_regions(&svg_img, "SVG");
}

#[test]
fn f59_boolean_vector_fallback_with_hidden_operands_renders_shadows_in_png_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut artboard = make_node("bool-vec-artboard", NodeKind::Frame, 0.0, 0.0, 80.0, 80.0);
    artboard.is_artboard = true;
    artboard.clips_content = true;

    let mut bool_node = make_node("bool-vec", NodeKind::BooleanOperation, 0.0, 0.0, 40.0, 40.0);
    bool_node.parent = Some(artboard.id.clone());
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.vector = Some(VectorData {
        path_commands: vec!["M 0 0 L 40 0 L 40 40 L 0 40 Z".to_owned()],
        ..VectorData::default()
    });
    bool_node.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            offset_x: 0.0,
            offset_y: 30.0,
            radius: 0.0,
            spread: 0.0,
            show_shadow_behind_node: true,
        },
        color_token: None,
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
            offset_x: 8.0,
            offset_y: 8.0,
            radius: 0.0,
            spread: 0.0,
        },
        color_token: None,
    });

    let mut hidden_child = make_node("bool-vec-hidden", NodeKind::Rectangle, 0.0, 0.0, 40.0, 40.0);
    hidden_child.visible = false;
    hidden_child.parent = Some(bool_node.id.clone());
    bool_node.children = vec![hidden_child.id.clone()];
    artboard.children = vec![bool_node.id.clone()];

    for node in [artboard, bool_node, hidden_child] {
        doc.nodes.insert(node.id.clone(), node);
    }

    let assert_shadows = |img: &RgbaImage, backend: &str| {
        let shadow = pixel_at(img, 20, 62);
        assert!(
            shadow[2] > 200 && shadow[0] < 40 && shadow[1] < 40 && shadow[3] > 200,
            "{backend}: expected opaque blue drop shadow at (20, 62), got {shadow:?}"
        );
        let inner = pixel_at(img, 4, 4);
        assert!(
            inner[1] > 200 && inner[0] < 40 && inner[2] < 40 && inner[3] > 200,
            "{backend}: expected opaque green inner shadow at (4, 4), got {inner:?}"
        );
    };

    let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("bool-vec-artboard"), &RasterOptions::default())
        .expect("render vector-fallback boolean png");
    assert_shadows(&png.image, "PNG");

    let svg = export_svg(
        &doc,
        &NodeId::new("bool-vec-artboard"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export vector-fallback boolean svg");
    roxmltree::Document::parse(&svg)
        .expect("exported vector-fallback boolean SVG must be valid XML");
    let svg_img = render_svg_to_rgba(&svg);
    assert_shadows(&svg_img, "SVG");
}

#[test]
fn f59_boolean_layer_blur_does_not_clip_offset_drop_shadow_in_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut artboard = make_node("bool-blur-artboard", NodeKind::Frame, 0.0, 0.0, 80.0, 100.0);
    artboard.is_artboard = true;
    artboard.clips_content = true;

    let mut bool_node = make_node(
        "bool-blur",
        NodeKind::BooleanOperation,
        0.0,
        0.0,
        40.0,
        40.0,
    );
    bool_node.parent = Some(artboard.id.clone());
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            offset_x: 0.0,
            offset_y: 45.0,
            radius: 0.0,
            spread: 0.0,
            show_shadow_behind_node: true,
        },
        color_token: None,
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 2.0 },
        color_token: None,
    });

    let mut rect_a = make_node("bool-blur-a", NodeKind::Rectangle, 0.0, 0.0, 24.0, 40.0);
    rect_a.parent = Some(bool_node.id.clone());
    let mut rect_b = make_node("bool-blur-b", NodeKind::Rectangle, 16.0, 0.0, 24.0, 40.0);
    rect_b.parent = Some(bool_node.id.clone());
    bool_node.children = vec![rect_a.id.clone(), rect_b.id.clone()];
    artboard.children = vec![bool_node.id.clone()];

    for node in [artboard, bool_node, rect_a, rect_b] {
        doc.nodes.insert(node.id.clone(), node);
    }

    let assert_shadow = |img: &RgbaImage, backend: &str| {
        let shadow = pixel_at(img, 20, 62);
        assert!(
            shadow[2] > 200 && shadow[0] < 40 && shadow[1] < 40 && shadow[3] > 200,
            "{backend}: expected opaque blue drop shadow at (20, 62), got {shadow:?}"
        );
    };

    let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("bool-blur-artboard"),
            &RasterOptions::default(),
        )
        .expect("render blurred boolean png");
    assert_shadow(&png.image, "PNG");

    let svg = export_svg(
        &doc,
        &NodeId::new("bool-blur-artboard"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export blurred boolean svg");
    roxmltree::Document::parse(&svg).expect("exported blurred boolean SVG must be valid XML");
    let svg_img = render_svg_to_rgba(&svg);
    assert_shadow(&svg_img, "SVG");
}

#[test]
fn f62_standalone_nested_occurrence_path_and_descendant_world_transforms() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let mut inst_doc = AkDesignDocument::default();
    let mut comp = make_node("comp", NodeKind::Component, 0.0, 0.0, 40.0, 40.0);
    let mut inner = make_node("inner", NodeKind::Rectangle, 4.0, 6.0, 24.0, 16.0);
    inner.parent = Some(comp.id.clone());
    inner.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    comp.children = vec![inner.id.clone()];

    let mut inst = make_node("inst-1", NodeKind::Instance, 10.0, 10.0, 40.0, 40.0);
    inst.component_id = Some(comp.id.clone());
    inst_doc.nodes.insert(comp.id.clone(), comp);
    inst_doc.nodes.insert(inner.id.clone(), inner);
    inst_doc.nodes.insert(inst.id.clone(), inst);
    inst_doc.pages.push(PageMeta {
        id: NodeId::new("page-inst"),
        name: "Instances".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("inst-1")],
    });

    let instances = expand_scene(&inst_doc, &NodeId::new("page-inst")).expect("expand instance");
    assert!(!inst_doc.nodes.contains_key(&NodeId::new("inst-1/inner")));
    assert!(instances.contains_key(&OccurrenceId::new("inst-1/inner")));
    let inst_resolved = ResolvedView {
        instances,
        ..ResolvedView::default()
    };

    let png_occ = Rasterizer::new(&inst_doc, &inst_resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("inst-1/inner"), &RasterOptions::default())
        .expect("render standalone nested instance occurrence");
    assert_eq!(png_occ.image.width, 24);
    assert_eq!(png_occ.image.height, 16);
    assert_eq!(pixel_at(&png_occ.image, 12, 8), [255, 0, 0, 255]);

    let svg_occ = export_svg(
        &inst_doc,
        &NodeId::new("inst-1/inner"),
        &inst_resolved,
        &shaper,
        &icons,
    )
    .expect("export standalone nested instance occurrence svg");
    let svg_occ_img = render_svg_to_rgba(&svg_occ);
    assert_eq!(svg_occ_img.width, 24);
    assert_eq!(svg_occ_img.height, 16);
    assert_eq!(pixel_at(&svg_occ_img, 12, 8), [255, 0, 0, 255]);

    let mut desc_doc = AkDesignDocument::default();
    let mut board = make_node("board", NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
    board.is_artboard = true;
    board.clips_content = true;
    let mut leaf = make_node("leaf", NodeKind::Rectangle, 0.0, 0.0, 20.0, 10.0);
    leaf.parent = Some(board.id.clone());
    leaf.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
    board.children = vec![leaf.id.clone()];
    desc_doc.nodes.insert(board.id.clone(), board);
    desc_doc.nodes.insert(leaf.id.clone(), leaf);
    desc_doc.pages.push(PageMeta {
        id: NodeId::new("page-desc-wt"),
        name: "DescWT".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("board")],
    });

    let mut desc_resolved = ResolvedView::default();
    desc_resolved.world_transforms.insert(
        OccurrenceId::new("board/leaf"),
        Transform2D {
            m00: 0.0,
            m01: -1.0,
            m02: 70.0,
            m10: 1.0,
            m11: 0.0,
            m12: 30.0,
        },
    );

    let desc_png = Rasterizer::new(&desc_doc, &desc_resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("page-desc-wt"), &RasterOptions::default())
        .expect("render page with descendant world transform");
    let desc_svg_img = render_svg_to_rgba(
        &export_svg(
            &desc_doc,
            &NodeId::new("page-desc-wt"),
            &desc_resolved,
            &shaper,
            &icons,
        )
        .expect("export page svg with descendant world transform"),
    );

    for (img, label) in [(&desc_png.image, "PNG"), (&desc_svg_img, "SVG")] {
        assert_eq!(
            pixel_at(img, 65, 40),
            [0, 0, 255, 255],
            "{label}: descendant must render at stored rotated/shifted world transform"
        );
        assert_eq!(
            pixel_at(img, 10, 5)[3],
            0,
            "{label}: original unshifted position must stay transparent"
        );
    }
}

#[test]
fn f117_boolean_vector_fallback_sharp_miter_tip_not_clipped_by_layer_blur() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut bool_node = make_node(
        "bool-miter",
        NodeKind::BooleanOperation,
        0.0,
        0.0,
        60.0,
        60.0,
    );
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.vector = Some(VectorData {
        path_commands: vec!["M 20 55 L 30 10 L 40 55 Z".to_owned()],
        ..VectorData::default()
    });
    bool_node.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 16.0,
        align: StrokeAlign::Center,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        ..Stroke::default()
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 2.0 },
        color_token: None,
    });
    doc.nodes.insert(bool_node.id.clone(), bool_node);

    let svg = export_svg(&doc, &NodeId::new("bool-miter"), &resolved, &shaper, &icons)
        .expect("export blurred boolean vector fallback svg");
    let parsed = roxmltree::Document::parse(&svg).expect("valid SVG XML");
    let filter = parsed
        .descendants()
        .find(|n| n.has_tag_name("filter"))
        .expect("layer blur filter element present");
    let parse_attr = |name: &str| -> f32 {
        filter
            .attribute(name)
            .unwrap_or_else(|| panic!("missing filter attr `{name}`"))
            .parse::<f32>()
            .unwrap_or_else(|e| panic!("invalid filter attr `{name}`: {e}"))
    };
    let fx = parse_attr("x");
    let fy = parse_attr("y");
    let fw = parse_attr("width");
    let fh = parse_attr("height");

    let (geom_min_x, geom_min_y, geom_max_x, geom_max_y) = (20.0_f32, 10.0_f32, 40.0_f32, 55.0_f32);
    assert!(
        fx <= geom_min_x - 32.0,
        "filter x={fx} must pad >= 32px left of {geom_min_x}"
    );
    assert!(
        fy <= geom_min_y - 32.0,
        "filter y={fy} must pad >= 32px above {geom_min_y}"
    );
    assert!(
        fx + fw >= geom_max_x + 32.0,
        "filter right={} must pad >= 32px right of {geom_max_x}",
        fx + fw
    );
    assert!(
        fy + fh >= geom_max_y + 32.0,
        "filter bottom={} must pad >= 32px below {geom_max_y}",
        fy + fh
    );
}
