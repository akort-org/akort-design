use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, Effect, EffectKind, FontSpec, GradientStop,
    NodeId, NodeKind, PageMeta, Paint, PaintKind, ResolvedView, SharedStyle, SharedStyleKind,
    Stroke, StrokeAlign, TextData, TextStyle, ThemeOverlay, Transform2D, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::raster::{RasterOptions, Rasterizer, export_svg};
use akort_design::scene::expand_scene;
use akort_design::variables::resolve_view_bindings;

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, pixel_at, render_svg_to_rgba, solid_paint,
};

#[test]
fn linear_burn_and_linear_dodge_exact_blending() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_blend = |mode: BlendMode| {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 16.0, 16.0);
        root.fills.push(solid_paint(0.5, 0.5, 0.5, 1.0));
        let mut overlay = make_node("ov", NodeKind::Rectangle, 0.0, 0.0, 16.0, 16.0);
        overlay.blend_mode = mode;
        overlay.fills.push(solid_paint(0.6, 0.4, 0.2, 1.0));
        root.children = vec![overlay.id.clone()];
        doc.nodes.insert(root.id.clone(), root);
        doc.nodes.insert(overlay.id.clone(), overlay);

        let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
        r.render_node(&NodeId::new("root"), &RasterOptions::default())
            .expect("blend render")
    };

    let burn = render_blend(BlendMode::LinearBurn);
    let idx = (8 * 16 + 8) * 4;
    let burn_px = &burn.image.pixels[idx..idx + 4];
    assert!((i32::from(burn_px[0]) - 26).abs() <= 2);
    assert!(burn_px[1] <= 1);
    assert!(burn_px[2] <= 1);
    assert_eq!(burn_px[3], 255);

    let dodge = render_blend(BlendMode::LinearDodge);
    let dodge_px = &dodge.image.pixels[idx..idx + 4];
    assert_eq!(dodge_px[0], 255);
    assert!((i32::from(dodge_px[1]) - 230).abs() <= 2);
    assert!((i32::from(dodge_px[2]) - 179).abs() <= 2);
    assert_eq!(dodge_px[3], 255);
}

#[test]
fn all_four_gradient_types_produce_distinct_pixel_output() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let stops = vec![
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
    ];
    let kinds = [
        PaintKind::GradientLinear {
            stops: stops.clone(),
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        PaintKind::GradientRadial {
            stops: stops.clone(),
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        PaintKind::GradientAngular {
            stops: stops.clone(),
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        PaintKind::GradientDiamond {
            stops,
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    ];

    let mut hashes = Vec::new();
    for (idx, kind) in kinds.into_iter().enumerate() {
        let mut doc = AkDesignDocument::default();
        let mut rect = make_node("g", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
        rect.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind,
        });
        doc.nodes.insert(rect.id.clone(), rect);
        let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
        let out = r
            .render_node(&NodeId::new("g"), &RasterOptions::default())
            .expect("render gradient");
        assert!(
            !hashes.contains(&out.png_sha256),
            "gradient variant {idx} collided with an earlier gradient"
        );
        hashes.push(out.png_sha256);
    }
    assert_eq!(hashes.len(), 4);
}

#[test]
fn f75_mode_bindings_and_shared_styles_change_png_and_svg_colors() {
    let hex = |s: &str| ColorRgba::from_hex(s).expect("valid hex color");
    let color_var = |name: &str, light: &str, dark: &str| VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Color,
        values_by_mode: BTreeMap::from([
            ("light".to_owned(), VariableValue::Color(hex(light))),
            ("dark".to_owned(), VariableValue::Color(hex(dark))),
        ]),
        description: None,
        semantic: None,
        usage: None,
    };

    let mut doc = AkDesignDocument {
        name: "ThemeCard".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    doc.collections.insert(
        "theme".to_owned(),
        VariableCollection {
            name: "theme".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
            ],
            variables: BTreeMap::from([
                (
                    "surface".to_owned(),
                    color_var("surface", "#f8fafc", "#0f172a"),
                ),
                (
                    "stroke".to_owned(),
                    color_var("stroke", "#2563eb", "#f59e0b"),
                ),
                ("grad".to_owned(), color_var("grad", "#22c55e", "#ef4444")),
                ("text".to_owned(), color_var("text", "#111827", "#f9fafb")),
                (
                    "shared_text".to_owned(),
                    color_var("shared_text", "#0f766e", "#f472b6"),
                ),
            ]),
        },
    );

    let neutral = ColorRgba::new(0.5, 0.5, 0.5, 1.0);
    doc.styles.insert(
        "style.surface".to_owned(),
        SharedStyle {
            name: "Surface".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: neutral,
                    token_ref: Some("theme.surface".to_owned()),
                },
            }],
            text_style: None,
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );
    doc.styles.insert(
        "style.shadow".to_owned(),
        SharedStyle {
            name: "Shadow".to_owned(),
            kind: SharedStyleKind::Effect,
            paints: Vec::new(),
            text_style: None,
            effects: vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::DropShadow {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 0.35),
                    offset_x: 0.0,
                    offset_y: 4.0,
                    radius: 4.0,
                    spread: 0.0,
                    show_shadow_behind_node: false,
                },
                color_token: None,
            }],
            documentation: None,
            guides: Vec::new(),
        },
    );
    doc.styles.insert(
        "style.body".to_owned(),
        SharedStyle {
            name: "Body".to_owned(),
            kind: SharedStyleKind::Text,
            paints: Vec::new(),
            text_style: Some(TextStyle {
                font: FontSpec {
                    family: "Inter".to_owned(),
                    style: "Regular".to_owned(),
                    weight: 500,
                    italic: false,
                },
                font_size: 14.0,
                color: Some(neutral),
                color_token: Some("theme.shared_text".to_owned()),
                ..TextStyle::default()
            }),
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );

    let mut card = make_node("card", NodeKind::Frame, 0.0, 0.0, 120.0, 104.0);
    card.is_artboard = true;
    card.clips_content = true;

    let mut surface = make_node("surface", NodeKind::Rectangle, 8.0, 8.0, 48.0, 36.0);
    surface.parent = Some(card.id.clone());
    surface
        .style_refs
        .insert("fill".to_owned(), "style.surface".to_owned());
    surface
        .style_refs
        .insert("effect".to_owned(), "style.shadow".to_owned());
    surface.strokes.push(Stroke {
        paint: Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: neutral,
                token_ref: Some("theme.stroke".to_owned()),
            },
        },
        weight: 4.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    });

    let mut grad = make_node("grad", NodeKind::Rectangle, 64.0, 8.0, 48.0, 36.0);
    grad.parent = Some(card.id.clone());
    grad.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: neutral,
                    token_ref: Some("theme.grad".to_owned()),
                },
                GradientStop {
                    position: 1.0,
                    color: hex("#334155"),
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    });

    let mut label = make_node("label", NodeKind::Text, 8.0, 54.0, 104.0, 22.0);
    label.parent = Some(card.id.clone());
    label
        .style_refs
        .insert("text".to_owned(), "style.body".to_owned());
    label.text = Some(TextData {
        content: "Theme".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 500,
                italic: false,
            },
            font_size: 14.0,
            color: None,
            color_token: None,
            ..TextStyle::default()
        },
        ..TextData::default()
    });

    let mut direct_label = make_node("direct-label", NodeKind::Text, 8.0, 78.0, 104.0, 22.0);
    direct_label.parent = Some(card.id.clone());
    direct_label.text = Some(TextData {
        content: "Direct".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 500,
                italic: false,
            },
            font_size: 14.0,
            color: Some(neutral),
            color_token: Some("theme.text".to_owned()),
            ..TextStyle::default()
        },
        ..TextData::default()
    });

    card.children = vec![
        surface.id.clone(),
        grad.id.clone(),
        label.id.clone(),
        direct_label.id.clone(),
    ];
    for node in [card, surface, grad, label, direct_label] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages.push(PageMeta {
        id: NodeId::new("page-1"),
        name: "Page 1".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("card")],
    });

    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let render_mode = |mode: &str| {
        let overlay = ThemeOverlay {
            active_modes: BTreeMap::from([("theme".to_owned(), mode.to_owned())]),
            ..ThemeOverlay::default()
        };
        let instances = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
        let (tokens, bindings) =
            resolve_view_bindings(&doc, &instances, Some(&overlay)).expect("resolve view bindings");
        let resolved = ResolvedView {
            active_modes: tokens.active_modes.clone(),
            tokens,
            bindings,
            instances,
            ..ResolvedView::default()
        };
        let raster = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("card"), &RasterOptions::default())
            .expect("render themed card png");
        let svg = export_svg(&doc, &NodeId::new("card"), &resolved, &shaper, &icons)
            .expect("export themed card svg");
        (raster, svg)
    };

    let (light_png, light_svg) = render_mode("light");
    let (dark_png, dark_svg) = render_mode("dark");

    assert_ne!(light_png.png_sha256, dark_png.png_sha256);

    let luma = |px: [u8; 4]| -> f32 {
        0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2])
    };
    let light_surface = pixel_at(&light_png.image, 32, 26);
    let dark_surface = pixel_at(&dark_png.image, 32, 26);
    assert_eq!(light_surface[3], 255);
    assert_eq!(dark_surface[3], 255);
    assert!(
        luma(light_surface) > luma(dark_surface) + 150.0,
        "expected light surface ({light_surface:?}) much brighter than dark ({dark_surface:?})"
    );

    let light_stroke = pixel_at(&light_png.image, 32, 10);
    let dark_stroke = pixel_at(&dark_png.image, 32, 10);
    assert!(
        light_stroke[2] > light_stroke[0].saturating_add(100),
        "expected blue stroke in light mode, got {light_stroke:?}"
    );
    assert!(
        dark_stroke[0] > dark_stroke[2].saturating_add(100),
        "expected amber stroke in dark mode, got {dark_stroke:?}"
    );

    let light_grad = pixel_at(&light_png.image, 66, 26);
    let dark_grad = pixel_at(&dark_png.image, 66, 26);
    assert!(
        light_grad[1] > light_grad[0].saturating_add(80),
        "expected green gradient start in light mode, got {light_grad:?}"
    );
    assert!(
        dark_grad[0] > dark_grad[1].saturating_add(80),
        "expected red gradient start in dark mode, got {dark_grad:?}"
    );

    assert!(
        pixel_at(&light_png.image, 32, 46)[3] > 0,
        "expected shared effect drop shadow below surface rect"
    );

    let mut light_shared_text_teal_px = 0usize;
    let mut dark_shared_text_pink_px = 0usize;
    for y in 54..76 {
        for x in 8..112 {
            let lpx = pixel_at(&light_png.image, x, y);
            if lpx[3] > 150
                && lpx[1] > lpx[0].saturating_add(60)
                && lpx[2] > lpx[0].saturating_add(60)
            {
                light_shared_text_teal_px += 1;
            }
            let dpx = pixel_at(&dark_png.image, x, y);
            if dpx[3] > 150
                && dpx[0] > dpx[1].saturating_add(80)
                && dpx[2] > dpx[1].saturating_add(40)
            {
                dark_shared_text_pink_px += 1;
            }
        }
    }
    assert!(
        light_shared_text_teal_px > 10,
        "expected teal text glyphs from shared text style in light mode, got {light_shared_text_teal_px}"
    );
    assert!(
        dark_shared_text_pink_px > 10,
        "expected pink text glyphs from shared text style in dark mode, got {dark_shared_text_pink_px}"
    );

    let mut light_direct_text_dark_px = 0usize;
    let mut dark_direct_text_bright_px = 0usize;
    for y in 78..100 {
        for x in 8..112 {
            let lpx = pixel_at(&light_png.image, x, y);
            if lpx[3] > 150 && luma(lpx) < 60.0 {
                light_direct_text_dark_px += 1;
            }
            let dpx = pixel_at(&dark_png.image, x, y);
            if dpx[3] > 150 && luma(dpx) > 200.0 {
                dark_direct_text_bright_px += 1;
            }
        }
    }
    assert!(
        light_direct_text_dark_px > 10,
        "expected dark text glyphs from direct color token in light mode, got {light_direct_text_dark_px}"
    );
    assert!(
        dark_direct_text_bright_px > 10,
        "expected light text glyphs from direct color token in dark mode, got {dark_direct_text_bright_px}"
    );

    assert_ne!(light_svg, dark_svg);
    roxmltree::Document::parse(&light_svg).expect("light SVG must be valid XML");
    roxmltree::Document::parse(&dark_svg).expect("dark SVG must be valid XML");
    for expected in [
        "#f8fafc",
        "#2563eb",
        "#22c55e",
        "#0f766e",
        "#111827",
        "feOffset",
        "feGaussianBlur",
        "operator=\"out\"",
        "flood-opacity=\"0.35\"",
    ] {
        assert!(
            light_svg.contains(expected),
            "expected light SVG to contain `{expected}`"
        );
    }
    for expected in [
        "#0f172a",
        "#f59e0b",
        "#ef4444",
        "#f472b6",
        "#f9fafb",
        "feOffset",
        "feGaussianBlur",
        "operator=\"out\"",
        "flood-opacity=\"0.35\"",
    ] {
        assert!(
            dark_svg.contains(expected),
            "expected dark SVG to contain `{expected}`"
        );
    }
    assert!(
        !light_svg.contains("#808080") && !dark_svg.contains("#808080"),
        "neutral fallback gray #808080 must be overridden by shared style and token bindings"
    );
}

#[test]
fn f107_boolean_stroke_scaled_and_gradient_parity_png_vs_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut board = make_node("board-bgrad", NodeKind::Frame, 0.0, 0.0, 100.0, 80.0);
    board.is_artboard = true;
    board.clips_content = true;

    let mut bool_node = make_node(
        "bool-grad",
        NodeKind::BooleanOperation,
        10.0,
        10.0,
        80.0,
        40.0,
    );
    bool_node.parent = Some(board.id.clone());
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.strokes.push(Stroke {
        paint: Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::GradientLinear {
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
                transform: Transform2D::identity(),
                interpolation: Default::default(),
            },
        },
        weight: 8.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });

    let mut left = make_node("bg-l", NodeKind::Rectangle, 0.0, 0.0, 48.0, 40.0);
    left.parent = Some(bool_node.id.clone());
    let mut right = make_node("bg-r", NodeKind::Rectangle, 32.0, 0.0, 48.0, 40.0);
    right.parent = Some(bool_node.id.clone());
    bool_node.children = vec![left.id.clone(), right.id.clone()];
    board.children = vec![bool_node.id.clone()];
    for n in [board, bool_node, left, right] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let png_1x = r
        .render_node(&NodeId::new("board-bgrad"), &RasterOptions::default())
        .expect("render 1x boolean gradient stroke");
    let png_2x = r
        .render_node(
            &NodeId::new("board-bgrad"),
            &RasterOptions {
                scale: 2.0,
                ..RasterOptions::default()
            },
        )
        .expect("render 2x boolean gradient stroke");
    let svg = export_svg(
        &doc,
        &NodeId::new("board-bgrad"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export boolean gradient stroke svg");
    let svg_img = render_svg_to_rgba(&svg);

    for (img, label) in [(&png_1x.image, "PNG 1x"), (&svg_img, "SVG 1x")] {
        let left_px = pixel_at(img, 5, 30);
        let mid_px = pixel_at(img, 50, 6);
        let right_px = pixel_at(img, 94, 30);
        assert!(
            left_px[0] > 200 && left_px[2] < 60 && left_px[3] > 200,
            "{label}: expected red left stroke, got {left_px:?}"
        );
        assert!(
            mid_px[0] > 90 && mid_px[2] > 90 && mid_px[3] > 200,
            "{label}: expected blended purple mid stroke, got {mid_px:?}"
        );
        assert!(
            right_px[2] > 200 && right_px[0] < 60 && right_px[3] > 200,
            "{label}: expected blue right stroke, got {right_px:?}"
        );
    }

    let left_2x = pixel_at(&png_2x.image, 10, 60);
    let right_2x = pixel_at(&png_2x.image, 188, 60);
    assert!(
        left_2x[0] > 200 && left_2x[2] < 60 && left_2x[3] > 200,
        "PNG 2x: expected red left stroke, got {left_2x:?}"
    );
    assert!(
        right_2x[2] > 200 && right_2x[0] < 60 && right_2x[3] > 200,
        "PNG 2x: expected blue right stroke, got {right_2x:?}"
    );
}
