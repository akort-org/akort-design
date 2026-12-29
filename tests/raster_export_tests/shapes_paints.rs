use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, BlendMode, CornerRadii, ImageScaleMode, LayoutBox, NodeId, NodeKind,
    OccurrenceId, Paint, PaintKind, ResolvedView, RgbaImage, Stroke, StrokeAlign, StrokeCap,
    StrokeWeights,
};
use akort_design::raster::{RasterOptions, Rasterizer, export_svg};

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, build_comprehensive_card_doc, make_node, make_solid_png,
    pixel_at, render_svg_to_rgba, solid_paint,
};

#[test]
fn deterministic_png_sha256_comprehensive_scene() {
    let (doc, assets) = build_comprehensive_card_doc();
    let resolved = ResolvedView::default();
    let shaper = MockTextShaper::new();
    let icons = MockIcons;

    let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let opts = RasterOptions::default();

    let out1 = rasterizer
        .render_node(&NodeId::new("card"), &opts)
        .expect("first render");
    let out2 = rasterizer
        .render_node(&NodeId::new("card"), &opts)
        .expect("second render");

    assert_eq!(out1.image.width, 254);
    assert_eq!(out1.image.height, 194);
    assert_eq!(out1.png_bytes, out2.png_bytes);
    assert_eq!(out1.png_sha256, out2.png_sha256);
    assert!(out1.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

    let codes: Vec<String> = out1.diagnostics.iter().map(|d| d.code.clone()).collect();
    assert!(codes.iter().any(|c| c == "TextPathFallback"));
    assert!(codes.iter().any(|c| c == "UnsupportedEffectDiagnostic"));
    assert!(codes.iter().any(|c| c == "UnsupportedPaintDiagnostic"));

    let expected_reserved = out1.image.budget_guard.reserved_bytes()
        + out1.budget_guard.reserved_bytes()
        + out2.image.budget_guard.reserved_bytes()
        + out2.budget_guard.reserved_bytes();
    assert!(expected_reserved >= 2 * 240 * 180 * 4);
    assert_eq!(opts.budget.current_bytes(), expected_reserved);
    drop(out1);
    drop(out2);
    assert_eq!(opts.budget.current_bytes(), 0);
}

#[test]
fn standalone_rotated_and_stroked_node_not_clipped_and_zero_layout_preserved() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut rect = make_node("rot-rect", NodeKind::Rectangle, 50.0, 80.0, 40.0, 20.0);
    rect.rotation = 45.0;
    rect.fills.push(solid_paint(0.1, 0.6, 0.9, 1.0));
    rect.strokes.push(Stroke {
        paint: solid_paint(0.9, 0.2, 0.1, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    doc.nodes.insert(rect.id.clone(), rect);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("rot-rect"), &RasterOptions::default())
        .expect("render standalone rotated stroked node");
    assert!(out.image.width > 48);
    assert!(out.image.height > 48);

    let center_idx =
        (((out.image.height / 2) * out.image.width + (out.image.width / 2)) * 4) as usize;
    assert_eq!(out.image.pixels[center_idx + 3], 255);

    let svg = export_svg(&doc, &NodeId::new("rot-rect"), &resolved, &shaper, &icons)
        .expect("export standalone rotated stroked svg");
    let xml = roxmltree::Document::parse(&svg).expect("valid svg xml");
    let svg_el = xml.root_element();
    let svg_w: f32 = svg_el.attribute("width").unwrap().parse().unwrap();
    let svg_h: f32 = svg_el.attribute("height").unwrap().parse().unwrap();
    assert!(svg_w > 48.0);
    assert!(svg_h > 48.0);

    let mut zero_doc = AkDesignDocument::default();
    let mut host = make_node("host", NodeKind::Frame, 0.0, 0.0, 64.0, 64.0);
    host.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut collapsed = make_node("collapsed", NodeKind::Rectangle, 10.0, 10.0, 40.0, 40.0);
    collapsed.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    host.children = vec![collapsed.id.clone()];
    zero_doc.nodes.insert(host.id.clone(), host);
    zero_doc.nodes.insert(collapsed.id.clone(), collapsed);

    let mut zero_resolved = ResolvedView::default();
    zero_resolved.layout.insert(
        OccurrenceId::new("host"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 64.0,
            height: 64.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 64.0,
            render_height: 64.0,
        },
    );
    zero_resolved.layout.insert(
        OccurrenceId::new("collapsed"),
        LayoutBox {
            x: 10.0,
            y: 10.0,
            width: 0.0,
            height: 0.0,
            render_x: 10.0,
            render_y: 10.0,
            render_width: 0.0,
            render_height: 0.0,
        },
    );

    let r_zero = Rasterizer::new(&zero_doc, &zero_resolved, &assets, &shaper, &icons);
    let zero_out = r_zero
        .render_node(&NodeId::new("host"), &RasterOptions::default())
        .expect("render host with zero-sized child");
    assert!(
        zero_out
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255_u8, 255, 255, 255])
    );
}

#[test]
fn polygon_and_star_reject_excessive_sides_before_alloc() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut poly = make_node("huge-poly", NodeKind::Polygon, 0.0, 0.0, 40.0, 40.0);
    poly.polygon_sides = Some(u32::MAX);
    poly.fills.push(solid_paint(0.2, 0.4, 0.8, 1.0));

    let mut star = make_node("huge-star", NodeKind::Star, 0.0, 0.0, 40.0, 40.0);
    star.polygon_sides = Some(u32::MAX);
    star.fills.push(solid_paint(0.8, 0.4, 0.2, 1.0));

    doc.nodes.insert(poly.id.clone(), poly);
    doc.nodes.insert(star.id.clone(), star);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    for id in ["huge-poly", "huge-star"] {
        let raster_err = r
            .render_node(&NodeId::new(id), &RasterOptions::default())
            .expect_err("excessive sides must fail in raster");
        assert!(matches!(
            raster_err,
            DesignError::LimitExceeded {
                limit: "MAX_POLYGON_SIDES",
                ..
            }
        ));
        let svg_err = export_svg(&doc, &NodeId::new(id), &resolved, &shaper, &icons)
            .expect_err("excessive sides must fail in svg");
        assert!(matches!(
            svg_err,
            DesignError::LimitExceeded {
                limit: "MAX_POLYGON_SIDES",
                ..
            }
        ));
    }
}

#[test]
fn image_scale_mode_fit_keeps_letterbox_bars_transparent() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("wide-red", make_solid_png(16, 4, [255, 0, 0, 255]));

    let mut doc = AkDesignDocument::default();
    let mut node = make_node("fit-box", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    node.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "wide-red".to_owned(),
            scale_mode: ImageScaleMode::Fit,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    });
    doc.nodes.insert(node.id.clone(), node);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("fit-box"), &RasterOptions::default())
        .expect("render fit image");

    let center = ((16 * 32 + 16) * 4) as usize;
    assert_eq!(
        &out.image.pixels[center..center + 4],
        &[255_u8, 0, 0, 255][..]
    );

    let top_bar = ((2 * 32 + 16) * 4) as usize;
    let bottom_bar = ((29 * 32 + 16) * 4) as usize;
    assert_eq!(
        &out.image.pixels[top_bar..top_bar + 4],
        &[0_u8, 0, 0, 0][..]
    );
    assert_eq!(
        &out.image.pixels[bottom_bar..bottom_bar + 4],
        &[0_u8, 0, 0, 0][..]
    );
}

#[test]
fn standalone_child_of_rotated_parent_renders_inside_crop_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut parent = make_node("rot-parent", NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
    parent.rotation = 90.0;
    let mut child = make_node("rot-child", NodeKind::Rectangle, 10.0, 20.0, 40.0, 10.0);
    child.parent = Some(parent.id.clone());
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    parent.children = vec![child.id.clone()];
    doc.nodes.insert(parent.id.clone(), parent);
    doc.nodes.insert(child.id.clone(), child);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("rot-child"), &RasterOptions::default())
        .expect("render standalone child of rotated parent");
    assert_eq!(out.image.width, 10);
    assert_eq!(out.image.height, 40);
    assert_eq!(pixel_at(&out.image, 5, 20), [255, 0, 0, 255]);

    let svg = export_svg(&doc, &NodeId::new("rot-child"), &resolved, &shaper, &icons)
        .expect("export standalone child of rotated parent");
    let svg_img = render_svg_to_rgba(&svg);
    assert_eq!(svg_img.width, 10);
    assert_eq!(svg_img.height, 40);
    assert_eq!(pixel_at(&svg_img, 5, 20), [255, 0, 0, 255]);
}

#[test]
fn zero_sized_clipping_container_clips_children_to_empty() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let mut doc = AkDesignDocument::default();
    let mut host = make_node("host", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
    host.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));

    let mut clip_box = make_node("clip-box", NodeKind::Frame, 0.0, 0.0, 30.0, 30.0);
    clip_box.parent = Some(host.id.clone());
    clip_box.clips_content = true;

    let mut leak = make_node("leak", NodeKind::Rectangle, 0.0, 0.0, 30.0, 30.0);
    leak.parent = Some(clip_box.id.clone());
    leak.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

    clip_box.children = vec![leak.id.clone()];
    host.children = vec![clip_box.id.clone()];
    doc.nodes.insert(host.id.clone(), host);
    doc.nodes.insert(clip_box.id.clone(), clip_box);
    doc.nodes.insert(leak.id.clone(), leak);

    let mut resolved = ResolvedView::default();
    resolved.layout.insert(
        OccurrenceId::new("host"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 40.0,
            height: 40.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 40.0,
            render_height: 40.0,
        },
    );
    resolved.layout.insert(
        OccurrenceId::new("clip-box"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 0.0,
            render_height: 0.0,
        },
    );
    resolved.layout.insert(
        OccurrenceId::new("leak"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 30.0,
            height: 30.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 30.0,
            render_height: 30.0,
        },
    );

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("host"), &RasterOptions::default())
        .expect("render host with 0x0 clipping container");
    assert!(
        out.image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255_u8, 255, 255, 255])
    );

    let svg = export_svg(&doc, &NodeId::new("host"), &resolved, &shaper, &icons)
        .expect("export host svg");
    assert!(!svg.contains(r#"data-node-id="leak""#));
    let svg_img = render_svg_to_rgba(&svg);
    assert!(
        svg_img
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255_u8, 255, 255, 255])
    );
}

#[test]
fn f64_asymmetric_per_side_strokes_preserve_rounded_corner_continuity() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_align = |align: StrokeAlign| {
        let mut doc = AkDesignDocument::default();
        let mut board = make_node("board", NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
        board.is_artboard = true;
        board.clips_content = true;

        let mut rect = make_node("rrect", NodeKind::Rectangle, 10.0, 10.0, 80.0, 80.0);
        rect.parent = Some(board.id.clone());
        rect.corner_radii = CornerRadii::uniform(20.0);
        rect.stroke_weights = Some(StrokeWeights {
            top: 10.0,
            right: 4.0,
            bottom: 10.0,
            left: 4.0,
        });
        rect.strokes.push(Stroke {
            paint: solid_paint(1.0, 0.0, 0.0, 1.0),
            weight: 4.0,
            align,
            ..Stroke::default()
        });
        board.children = vec![rect.id.clone()];
        doc.nodes.insert(board.id.clone(), board);
        doc.nodes.insert(rect.id.clone(), rect);

        let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("board"), &RasterOptions::default())
            .expect("render asymmetric per-side stroke png");
        let svg = export_svg(&doc, &NodeId::new("board"), &resolved, &shaper, &icons)
            .expect("export asymmetric per-side stroke svg");
        let svg_img = render_svg_to_rgba(&svg);
        (png, svg_img)
    };

    let (inside_png, inside_svg) = render_align(StrokeAlign::Inside);
    for (img, label) in [(&inside_png.image, "PNG"), (&inside_svg, "SVG")] {
        let corner_red = (15..22)
            .filter(|&d| {
                let px = pixel_at(img, d, d);
                px[0] > 180 && px[3] > 180
            })
            .count();
        assert!(
            corner_red >= 2,
            "{label}: inside corner must not have a gap"
        );
        assert_eq!(pixel_at(img, 11, 11)[3], 0);
    }

    let (center_png, center_svg) = render_align(StrokeAlign::Center);
    for (img, label) in [(&center_png.image, "PNG"), (&center_svg, "SVG")] {
        let corner_red = (13..20)
            .filter(|&d| {
                let px = pixel_at(img, d, d);
                px[0] > 180 && px[3] > 180
            })
            .count();
        assert!(
            corner_red >= 2,
            "{label}: center corner must stay continuous"
        );
        let corner = pixel_at(img, 8, 8)[3];
        assert_eq!(
            corner, 255,
            "{label}: Figma draws centred sides as bars that ignore the radius"
        );
    }

    let (outside_png, outside_svg) = render_align(StrokeAlign::Outside);
    for (img, label) in [(&outside_png.image, "PNG"), (&outside_svg, "SVG")] {
        let corner_red = (11..18)
            .filter(|&d| {
                let px = pixel_at(img, d, d);
                px[0] > 180 && px[3] > 180
            })
            .count();
        assert!(
            corner_red >= 2,
            "{label}: outside corner must stay continuous"
        );
        assert!(
            pixel_at(img, 7, 1)[3] > 200,
            "{label}: Figma gives outside sides a square outer corner"
        );
    }
}

#[test]
fn f70_asymmetric_rounded_corner_not_clamped_to_half_edge() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut rect = make_node("asym-r", NodeKind::Rectangle, 0.0, 0.0, 100.0, 100.0);
    rect.corner_radii = CornerRadii {
        top_left: 80.0,
        top_right: 0.0,
        bottom_right: 0.0,
        bottom_left: 0.0,
    };
    rect.corner_smoothing = 0.0;
    rect.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    doc.nodes.insert(rect.id.clone(), rect);

    let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("asym-r"), &RasterOptions::default())
        .expect("render asymmetric rounded rect png");
    assert_eq!(pixel_at(&png.image, 18, 18)[3], 0);
    assert_eq!(pixel_at(&png.image, 50, 50), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&png.image, 95, 5), [255, 0, 0, 255]);

    let svg = export_svg(&doc, &NodeId::new("asym-r"), &resolved, &shaper, &icons)
        .expect("export asymmetric rounded rect svg");
    assert!(svg.contains("M 80 0"), "expected M 80 0 in SVG:\n{svg}");
    assert!(
        !svg.contains("M 50 0"),
        "radius must not clamp to 50:\n{svg}"
    );

    let svg_img = render_svg_to_rgba(&svg);
    assert_eq!(pixel_at(&svg_img, 18, 18)[3], 0);
    assert_eq!(pixel_at(&svg_img, 50, 50), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&svg_img, 95, 5), [255, 0, 0, 255]);
}

#[test]
fn f76_line_and_triangle_arrow_caps_render_in_png_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_cap = |cap: StrokeCap| {
        let mut doc = AkDesignDocument::default();
        let mut board = make_node("board", NodeKind::Frame, 0.0, 0.0, 140.0, 40.0);
        board.is_artboard = true;
        board.clips_content = true;

        let mut line = make_node("arrow-line", NodeKind::Line, 20.0, 20.0, 100.0, 0.0);
        line.parent = Some(board.id.clone());
        line.strokes.push(Stroke {
            paint: solid_paint(1.0, 0.0, 0.0, 1.0),
            weight: 4.0,
            align: StrokeAlign::Center,
            cap,
            ..Stroke::default()
        });
        board.children = vec![line.id.clone()];
        doc.nodes.insert(board.id.clone(), board);
        doc.nodes.insert(line.id.clone(), line);

        let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("board"), &RasterOptions::default())
            .expect("render arrow line png");
        let svg = export_svg(&doc, &NodeId::new("board"), &resolved, &shaper, &icons)
            .expect("export arrow line svg");
        (png, svg)
    };

    let (none_png, none_svg) = render_cap(StrokeCap::None);
    let (line_png, line_svg) = render_cap(StrokeCap::LineArrow);
    let (tri_png, tri_svg) = render_cap(StrokeCap::TriangleArrow);

    let count_wing_pixels = |img: &RgbaImage| -> usize {
        let mut count = 0;
        for y in 12..16 {
            for x in 105..125 {
                let px = pixel_at(img, x, y);
                if px[0] > 150 && px[3] > 50 {
                    count += 1;
                }
            }
        }
        count
    };

    assert_eq!(count_wing_pixels(&none_png.image), 0);
    assert!(count_wing_pixels(&line_png.image) > 10);
    assert!(count_wing_pixels(&tri_png.image) > 10);
    assert_ne!(line_png.png_sha256, tri_png.png_sha256);

    let count_svg_paths = |svg: &str| -> usize {
        let parsed = roxmltree::Document::parse(svg).expect("valid arrow SVG XML");
        usvg::Tree::from_str(svg, &usvg::Options::default()).expect("valid usvg arrow tree");
        parsed
            .descendants()
            .filter(|n| n.has_tag_name("path"))
            .count()
    };
    assert_eq!(count_svg_paths(&none_svg), 0);
    assert!(count_svg_paths(&line_svg) >= 1);
    assert!(count_svg_paths(&tri_svg) >= 1);
}
